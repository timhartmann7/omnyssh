<script lang="ts">
  // A live terminal tab (tech-gui.md §3.1). One instance per terminal session, kept
  // mounted for the session's whole life — hidden, not destroyed, when another entity
  // is active — so scrollback and the byte stream survive tab switches. Raw output
  // arrives on a per-session channel (§3.3/§3.6); keystrokes/resizes go back over the
  // terminal commands. Subscribes to the theme store and re-themes live (§5.1).
  import '@xterm/xterm/css/xterm.css';
  import { onMount, onDestroy } from 'svelte';
  import { get } from 'svelte/store';
  import type { Terminal } from '@xterm/xterm';
  import type { FitAddon } from '@xterm/addon-fit';
  import type { SearchAddon } from '@xterm/addon-search';
  import type { WebglAddon } from '@xterm/addon-webgl';
  import { Channel } from '@tauri-apps/api/core';
  import { theme } from '#lib/stores/theme';
  import {
    resolveTerminalFontFamily,
    terminalFont
  } from '#lib/stores/terminalFont';
  import { xtermTheme } from '#lib/theme/terminalTheme';
  import { sessions, type Session } from '#lib/stores/sessions';
  import { requestCloseSession } from '#lib/stores/navigation';
  import { terminalDidExit } from '#lib/ipc/router';
  import { lastError } from '#lib/stores/notifications';
  import { dialogs } from '#lib/stores/dialogs';
  import { palette } from '#lib/stores/palette';
  import { isStreamerChord } from '#lib/stores/ui';
  import { activeEntity } from '#lib/stores/activeEntity';
  import {
    terminalOpen,
    terminalWrite,
    terminalResize,
    terminalClose,
    terminalPaste,
    terminalCopy,
    clipboardReadText,
    clipboardWriteText
  } from '#lib/ipc/commands';
  import { shouldFadeTop } from './terminalFade';
  import {
    bufferText,
    chunkBytes,
    closesEndedTab,
    isCopyAllShortcut,
    isCopyInsert,
    isCopyShortcut,
    isFindShortcut,
    isMultiLine,
    isPasteShortcut,
    layoutFallback,
    lineCount,
    middleClickPastes,
    rightClickAction,
    trimCopied
  } from './terminalInput';
  import { HIGHLIGHT_LIMIT, seedQuery } from './terminalFind';
  import TerminalFind from './TerminalFind.svelte';
  import { parseOsc52Write } from './terminalOsc52';
  import {
    buildTmuxAttachCommand,
    createReconnectGuard,
    sanitizeTmuxSessionName
  } from './terminalReconnect';
  import { emitBroadcast, subscribeBroadcast } from '#lib/stores/workspaceLayout';
  import { clipboardPrefs } from '#lib/stores/clipboard';
  import { generalConfigStore } from '#lib/stores/generalConfig';
  import Modal from '#lib/components/Modal.svelte';
  import { isMac, isWindows } from '#lib/platform';
  import type { TerminalBytes } from '#lib/bindings';

  let {
    session,
    active,
    focused = active,
    inSplit = false,
    paneStyle = '',
    broadcastActive = false,
    onFocusPane
  }: {
    session: Session;
    active: boolean;
    focused?: boolean;
    inSplit?: boolean;
    paneStyle?: string;
    broadcastActive?: boolean;
    onFocusPane?: () => void;
  } = $props();

  // The Nerd Font families come after the generic `monospace`, not merely after the
  // named system ones: the named list is macOS/Windows-only, so on a Linux desktop a
  // patched font ahead of the generic would become the terminal's Latin face and size
  // its cell from itself. Per-character fallback continues past a generic family, so the
  // Private Use Area glyphs (starship, powerlevel10k, eza --icons) still reach the tail.
  // Within the tail, the single-width variants come first — Nerd Fonts v3 ships icons at
  // double width in the bare family and one cell wide in its `Mono` twin.
  const MONO =
    'ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace, ' +
    '"Symbols Nerd Font Mono", "Symbols Nerd Font", "MesloLGS NF", ' +
    '"JetBrainsMono Nerd Font Mono", "JetBrainsMono Nerd Font", ' +
    '"Hack Nerd Font Mono", "Hack Nerd Font", ' +
    '"FiraCode Nerd Font Mono", "FiraCode Nerd Font"';
  // One encoder for the keystroke hot path instead of one per input event.
  const ENCODER = new TextEncoder();

  // A large paste arrives as one onData; sending it as a single number[] would freeze
  // the UI thread (§9). Split into bounded chunks and drain them sequentially via an
  // array queue so long sessions never accumulate chained promise closures.
  const inputQueue: Uint8Array[] = [];
  let drainingInput = false;
  function sendInputLocal(bytes: Uint8Array): void {
    if (termId == null || bytes.length === 0 || ended()) return;
    for (const chunk of chunkBytes(bytes)) {
      inputQueue.push(chunk);
    }
    if (drainingInput) return;
    drainingInput = true;
    void (async () => {
      try {
        while (inputQueue.length > 0) {
          if (destroyed || termId == null) {
            inputQueue.length = 0;
            return;
          }
          const chunk = inputQueue.shift()!;
          try {
            await terminalWrite(termId, Array.from(chunk));
          } catch {
            inputQueue.length = 0;
            return;
          }
        }
      } finally {
        drainingInput = false;
      }
    })();
  }

  function sendInput(bytes: Uint8Array): void {
    sendInputLocal(bytes);
    if (broadcastActive && active && focused && bytes.length > 0) {
      emitBroadcast(session.id, bytes);
    }
  }

  /** No dialog or palette holds the keyboard: keystrokes meant for a key passphrase
   *  must never reach the shell. */
  function keyboardFree(): boolean {
    return get(dialogs).length === 0 && !get(palette).open;
  }

  /** The remote side ended the session (or it failed / was restored): the tab stays for
   *  its last output and reconnect controls, and the backend has nothing left to write. */
  function ended(): boolean {
    return get(sessions).some(
      (s) => s.id === session.id && (s.status === 'closed' || s.status === 'failed')
    );
  }

  const connectGuard = createReconnectGuard();
  let tmuxInput = $state('');
  $effect(() => {
    if (session.tmuxSession && !tmuxInput) {
      tmuxInput = session.tmuxSession;
    }
  });
  const tmuxValid = $derived(sanitizeTmuxSessionName(tmuxInput) !== null);
  const showReconnectBanner = $derived(
    session.status === 'closed' || session.status === 'failed'
  );
  let broadcastUnsub: (() => void) | undefined;
  let reconnectRunner: ((withTmux?: string) => void) | undefined;

  let container: HTMLDivElement;
  let term: Terminal | undefined;
  let fitAddon: FitAddon | undefined;
  let webglAddon: WebglAddon | undefined;
  let WebglAddonCtor: (new () => WebglAddon) | undefined;
  let webglUnsupported = false;
  let searchAddon = $state<SearchAddon | undefined>();
  let findOpen = $state(false);
  let findSeed = $state('');
  let findBar: TerminalFind | undefined = $state();
  let termId: number | undefined;
  let destroyed = false;
  let connected = false;
  let ready = $state(false);
  let themeUnsub: (() => void) | undefined;
  let fontUnsub: (() => void) | undefined;
  let resizeObserver: ResizeObserver | undefined;
  let fitScheduled = false;
  // The top-edge fade dissolves scrolled output into the top edge, but never the live
  // prompt: after `clear`/Ctrl+L the cursor homes to the top, so the fade must lift
  // there (see terminalFade). Coalesced to at most once per animation frame so heavy
  // output or scrolling never hammers Svelte reactivity.
  let scrolled = $state(false);
  let scrollRaf: number | undefined;
  function syncScrolled(): void {
    const buf = term?.buffer.active;
    const next = !!buf && shouldFadeTop(buf.viewportY, buf.baseY, buf.cursorY);
    if (next !== scrolled) scrolled = next;
  }
  function scheduleSyncScrolled(): void {
    if (!active || scrollRaf !== undefined) return;
    scrollRaf = requestAnimationFrame(() => {
      scrollRaf = undefined;
      if (!destroyed) syncScrolled();
    });
  }

  /** Attach GPU-accelerated WebGL renderer to the active tab, with automatic DOM
   *  fallback if WebGL is unavailable or loses context. Detaching on inactive tabs
   *  keeps total WebGL contexts at <= 1 regardless of how many tabs are open. */
  function attachWebgl(): void {
    if (!term || !WebglAddonCtor || webglAddon || webglUnsupported || destroyed) return;
    try {
      const addon = new WebglAddonCtor();
      addon.onContextLoss(() => {
        detachWebgl();
      });
      term.loadAddon(addon);
      webglAddon = addon;
    } catch {
      webglUnsupported = true;
    }
  }

  function detachWebgl(): void {
    if (!webglAddon) return;
    try {
      webglAddon.dispose();
    } catch {
      // ignore if terminal already disposed
    }
    webglAddon = undefined;
  }

  // ── Copy & paste (PuTTY-style; see stores/clipboard) ──────────────────────────────
  const errText = (err: unknown): string => (err instanceof Error ? err.message : String(err));

  // Selection copies ride xterm's own serialization (getSelection), which joins
  // soft-wrapped rows through their isWrapped flags. Residual wrapped-line glitches on
  // resized scrollback or under the WebGL renderer are open upstream xterm.js
  // defects (issues 3482 and 4000) — investigation and workarounds:
  // doc/wrapped-line-selection.md (#57). Do not reimplement serialization here without
  // reading that note: column-mode and wide-char handling would regress.
  function copySelection(): boolean {
    if (!term?.hasSelection()) return false;
    let text = term.getSelection();
    if (clipboardPrefs.get().trimTrailingWhitespace) text = trimCopied(text);
    if (!text) return false;
    clipboardWriteText(text).catch((err) => lastError.set(`Copy failed: ${errText(err)}`));
    return true;
  }

  let toast = $state<string | null>(null);
  let toastTimer: ReturnType<typeof setTimeout> | undefined;
  function flash(message: string): void {
    toast = message;
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => (toast = null), 1600);
  }

  function copyAll(): void {
    if (!term) return;
    const text = bufferText(term.buffer.active, isWindows ? '\r\n' : '\n');
    if (!text) {
      flash('Nothing to copy');
      return;
    }
    const lines = text.split(isWindows ? '\r\n' : '\n').length;
    clipboardWriteText(text).then(
      () => flash(`Copied ${lines} line${lines === 1 ? '' : 's'}`),
      (err) => lastError.set(`Copy failed: ${errText(err)}`)
    );
  }

  let menu = $state<{ x: number; y: number; hasSelection: boolean } | null>(null);

  function openMenu(e: MouseEvent): void {
    const x = Math.min(e.clientX, window.innerWidth - 184);
    const y = Math.min(e.clientY, window.innerHeight - 168);
    menu = { x: Math.max(4, x), y: Math.max(4, y), hasSelection: !!term?.hasSelection() };
  }

  function closeMenu(): void {
    if (!menu) return;
    menu = null;
    if (get(dialogs).length === 0) term?.focus();
  }

  function menuAction(action: 'copy' | 'paste' | 'copyAll' | 'selectAll'): void {
    closeMenu();
    if (action === 'copy') copySelection();
    else if (action === 'paste') pasteFromClipboard();
    else if (action === 'copyAll') copyAll();
    else term?.selectAll();
  }

  function onMenuKey(e: KeyboardEvent): void {
    if (menu && e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation();
      closeMenu();
    }
  }
  function onMenuOutside(e: MouseEvent): void {
    if (menu && !(e.target as Element | null)?.closest?.('[data-term-menu]')) menu = null;
  }

  let pendingPaste = $state<string | null>(null);

  function deliverPaste(text: string): void {
    if (!term || !text || ended()) return;
    term.paste(text);
  }

  function pasteText(text: string): void {
    if (!text || ended()) return;
    if (clipboardPrefs.get().confirmMultiLinePaste && isMultiLine(text)) {
      pendingPaste = text;
      return;
    }
    deliverPaste(text);
  }

  function pasteFromClipboard(): void {
    if (ended()) return;
    clipboardReadText().then(pasteText, (readErr) => {
      if (navigator.clipboard?.readText) {
        navigator.clipboard.readText().then(pasteText, () => {
          terminalPaste().catch(() => lastError.set(`Paste failed: ${errText(readErr)}`));
        });
      } else {
        terminalPaste().catch(() => lastError.set(`Paste failed: ${errText(readErr)}`));
      }
    });
  }

  function confirmPaste(): void {
    const text = pendingPaste;
    pendingPaste = null;
    if (text) deliverPaste(text);
  }

  function mouseTracking(): boolean {
    return (term?.modes.mouseTrackingMode ?? 'none') !== 'none';
  }

  let autoCopied = false;
  let selectionChangedSinceDown = false;

  function onMouseUp(e: MouseEvent): void {
    if (e.button !== 0 || destroyed || !clipboardPrefs.get().copyOnSelect) return;
    setTimeout(() => {
      // Only auto-copy when this mouse gesture actually created or changed a selection
      // (a plain focus-click into the window must never overwrite the OS clipboard).
      if (selectionChangedSinceDown && !autoCopied && copySelection()) {
        autoCopied = true;
      }
      selectionChangedSinceDown = false;
    }, 0);
  }

  function onContextMenu(e: MouseEvent): void {
    e.preventDefault();
    const action = rightClickAction(
      clipboardPrefs.get().rightClick,
      !!term?.hasSelection(),
      mouseTracking(),
      e.shiftKey,
      e.ctrlKey
    );
    if (action === 'menu') {
      openMenu(e);
      return;
    }
    if (action === 'copy') {
      copySelection();
      term?.clearSelection();
    } else if (action === 'paste') {
      pasteFromClipboard();
    }
    term?.focus();
  }

  let middleTaken = false;

  function onMiddleUp(e: MouseEvent): void {
    if (e.button !== 1 || !middleTaken) return;
    middleTaken = false;
    e.preventDefault();
    e.stopPropagation();
  }

  function onMouseDown(e: MouseEvent): void {
    if (e.button === 0) {
      selectionChangedSinceDown = false;
      window.addEventListener('mouseup', onMouseUp, { once: true });
      return;
    }
    if (e.button !== 1) return;
    if (!middleClickPastes(clipboardPrefs.get().middleClickPaste, mouseTracking(), e.shiftKey)) return;
    e.preventDefault();
    e.stopPropagation();
    middleTaken = true;
    pasteFromClipboard();
    term?.focus();
  }

  function onNativePaste(e: ClipboardEvent): void {
    if (!clipboardPrefs.get().confirmMultiLinePaste) return;
    const text = e.clipboardData?.getData('text/plain') ?? '';
    if (!isMultiLine(text)) return;
    e.preventDefault();
    e.stopPropagation();
    pasteText(text);
  }

  /** Fit the terminal to its container and tell the backend, but only while visible —
   *  a hidden (display:none) container measures 0, so it refits when shown instead. */
  function safeFit(): void {
    if (!term || !fitAddon || !active) return;
    try {
      fitAddon.fit();
    } catch {
      return;
    }
    if (termId != null && !ended()) void terminalResize(termId, term.cols, term.rows).catch(() => {});
  }

  /** Open the find bar, or take it back to the query if it is already open. A one-line
   *  selection becomes the query, as in most editors. */
  function openFind(): void {
    const seed = seedQuery(term?.getSelection() ?? '');
    if (findOpen) {
      findBar?.focus(seed);
    } else {
      findSeed = seed;
      findOpen = true;
    }
  }

  function closeFind(): void {
    findOpen = false;
    if (keyboardFree()) term?.focus();
  }

  function scheduleFit(): void {
    if (fitScheduled) return;
    fitScheduled = true;
    requestAnimationFrame(() => {
      fitScheduled = false;
      safeFit();
    });
  }

  onMount(() => {
    void (async () => {
      const [{ Terminal }, { FitAddon }, { SearchAddon }, webglMod] = await Promise.all([
        import('@xterm/xterm'),
        import('@xterm/addon-fit'),
        import('@xterm/addon-search'),
        import('@xterm/addon-webgl').catch(() => null)
      ]);
      if (destroyed) return;
      WebglAddonCtor = webglMod?.WebglAddon;

      const initialFont = terminalFont.get();
      term = new Terminal({
        fontFamily: resolveTerminalFontFamily(initialFont.fontFamily),
        fontSize: initialFont.fontSize,
        cursorBlink: true,
        scrollback: 5000,
        // The search addon highlights matches through registerDecoration, which xterm
        // still gates as proposed API.
        allowProposedApi: true,
        // Right-click is ours (paste / copy-or-paste), so it must not first replace
        // the selection with the word under the pointer.
        rightClickSelectsWord: false
      });
      fitAddon = new FitAddon();
      term.loadAddon(fitAddon);
      const search = new SearchAddon({ highlightLimit: HIGHLIGHT_LIMIT });
      term.loadAddon(search);
      searchAddon = search;
      term.open(container);
      if (active) attachWebgl();
      term.onScroll(scheduleSyncScrolled);
      term.onSelectionChange(() => {
        autoCopied = false;
        selectionChangedSinceDown = true;
      });
      container.addEventListener('contextmenu', onContextMenu);
      container.addEventListener('mousedown', onMouseDown, true);
      container.addEventListener('mouseup', onMiddleUp, true);
      container.addEventListener('auxclick', onMiddleUp, true);
      container.addEventListener('paste', onNativePaste, true);
      window.addEventListener('keydown', onMenuKey, true);
      window.addEventListener('mousedown', onMenuOutside, true);

      // OSC 52 clipboard writes from remote TUI apps (e.g. Ariadne, tmux, vim) over SSH.
      // Routed through the native Rust clipboard command so writes succeed asynchronously
      // without requiring a webview user gesture; falls back to navigator.clipboard if needed.
      term.parser.registerOscHandler(52, (data) => {
        // Opt-out ([general] osc52_enabled = false): drop every remote copy request.
        // Unloaded config counts as enabled, matching the Rust default of true.
        if (generalConfigStore.value?.osc52Enabled === false) {
          return true;
        }
        const text = parseOsc52Write(data);
        if (text !== null) {
          void terminalCopy(text).catch(() => {
            void navigator.clipboard?.writeText(text).catch(() => {});
          });
        }
        return true;
      });

      // The #1 theme-regression guard (§5.1): push the matching xterm theme to this
      // terminal — including already-open ones — whenever the store flips. Its
      // synchronous first call (pre-paint) also sets the initial theme.
      themeUnsub = theme.subscribe((t) => {
        if (term) term.options.theme = xtermTheme(t);
      });
      fontUnsub = terminalFont.subscribe((f) => {
        if (!term) return;
        const nextFamily = resolveTerminalFontFamily(f.fontFamily);
        if (term.options.fontFamily !== nextFamily || term.options.fontSize !== f.fontSize) {
          term.options.fontFamily = nextFamily;
          term.options.fontSize = f.fontSize;
          scheduleFit();
        }
      });

      // Route raw output into xterm and open a PTY session. Wrapped in a reusable helper
      // with a monotonic generation guard so reconnecting reuses this tab and scrollback
      // without racing stale async opens (issue 13).
      async function openPty(tmuxToAttach?: string): Promise<void> {
        const gen = connectGuard.next();
        const prevTermId = termId;
        termId = undefined;
        connected = false;
        inputQueue.length = 0;
        if (prevTermId != null) {
          void terminalClose(prevTermId).catch(() => {});
        }
        sessions.setTermId(session.id, undefined);
        sessions.clearRestored(session.id);
        sessions.setStatus(session.id, 'connecting');
        const cleanTmux = tmuxToAttach ? sanitizeTmuxSessionName(tmuxToAttach) ?? undefined : undefined;
        if (cleanTmux) {
          sessions.setTmuxSession(session.id, cleanTmux);
          tmuxInput = cleanTmux;
        }

        let pendingTmuxCmd = cleanTmux ? buildTmuxAttachCommand(cleanTmux) : null;
        let tmuxFallbackTimer: ReturnType<typeof setTimeout> | undefined;

        const sendPendingTmux = (): void => {
          if (!pendingTmuxCmd || !connectGuard.isCurrent(gen) || destroyed) return;
          const cmd = pendingTmuxCmd;
          pendingTmuxCmd = null;
          if (tmuxFallbackTimer !== undefined) {
            clearTimeout(tmuxFallbackTimer);
            tmuxFallbackTimer = undefined;
          }
          sendInputLocal(ENCODER.encode(cmd));
        };

        const channel = new Channel<TerminalBytes>();
        channel.onmessage = (msg) => {
          if (!term || !connectGuard.isCurrent(gen)) return;
          if (!connected) {
            connected = true;
            if (!ended()) sessions.setStatus(session.id, 'connected');
            if (pendingTmuxCmd) {
              // Give the remote shell a brief moment to finish its prompt before sending tmux attach.
              tmuxFallbackTimer = setTimeout(sendPendingTmux, 150);
            }
          }
          term.write(new Uint8Array(msg as unknown as ArrayBuffer), scheduleSyncScrolled);
        };

        try {
          safeFit();
          const id = await terminalOpen(
            session.hostName,
            term?.cols || 80,
            term?.rows || 24,
            channel
          );
          if (destroyed || !connectGuard.isCurrent(gen)) {
            void terminalClose(id).catch(() => {});
            return;
          }
          termId = id;
          sessions.setTermId(session.id, id);
          const exited = terminalDidExit(id);
          if (exited === false) {
            sessions.setStatus(session.id, 'failed');
            return;
          }
          if (exited) {
            sessions.setStatus(session.id, 'closed');
            return;
          }
          if (pendingTmuxCmd) {
            tmuxFallbackTimer = setTimeout(sendPendingTmux, 600);
          }
          if (active && focused && keyboardFree()) term?.focus();
        } catch (err) {
          if (!connectGuard.isCurrent(gen)) return;
          lastError.set(err instanceof Error ? err.message : String(err));
          sessions.setStatus(session.id, 'failed');
        }
      }

      reconnectRunner = (withTmux?: string) => {
        if (destroyed || !term) return;
        term.write(`\r\n\x1b[2m--- Reconnecting to ${session.hostName} ---\x1b[0m\r\n`);
        void openPty(withTmux);
      };

      broadcastUnsub = subscribeBroadcast((senderId, bytes) => {
        if (senderId === session.id || !active || !broadcastActive || destroyed || ended()) return;
        sendInputLocal(bytes);
      });

      // Copy takes Ctrl+Shift+C whether or not anything is selected, so the chord never
      // reaches the shell. Returning false only keeps xterm out of it; the default is
      // ours to stop. The write happens inside the keydown, which WebKit requires.
      term.attachCustomKeyEventHandler((e) => {
        // The streamer chord belongs to the window (AppShell), never to the shell, where
        // a ^S would stop its output.
        if (isStreamerChord(e)) return false;
        // Find works on an ended session too: its last output is what is left to read.
        if (isFindShortcut(e, isMac)) {
          e.preventDefault();
          openFind();
          return false;
        }
        if (isCopyAllShortcut(e, isMac)) {
          e.preventDefault();
          copyAll();
          return false;
        }
        if (isCopyShortcut(e, isMac) || isCopyInsert(e)) {
          e.preventDefault();
          copySelection();
          return false;
        }
        if (isPasteShortcut(e, isMac)) {
          e.preventDefault();
          e.stopPropagation();
          pasteFromClipboard();
          return false;
        }
        // An ended session takes no input: Enter or Esc closes the tab, and xterm gets
        // no other key (`sendInput` drops anything that still gets through).
        if (ended()) {
          if (closesEndedTab(e)) {
            e.preventDefault();
            requestCloseSession(session.id);
          } else if (e.type === 'keydown' && e.key === 'Tab') {
            // xterm no longer takes Tab here, and moving focus off the terminal
            // would hand the Enter that closes the tab to a button.
            e.preventDefault();
          }
          return false;
        }
        // Under a non-Latin layout WebKitGTK names no key; the physical one stands in.
        const fallback = layoutFallback(e);
        if (!fallback) return true;
        // As xterm does with a key it handles: nothing else acts on it.
        e.preventDefault();
        e.stopPropagation();
        if (fallback.kind === 'control') {
          term?.input(fallback.data);
        } else {
          pasteFromClipboard();
        }
        return false;
      });
      // Text keystrokes/paste are UTF-8; onBinary carries raw 8-bit sequences
      // (e.g. legacy mouse reporting) that must go byte-for-byte, not re-encoded.
      term.onData((data) => sendInput(ENCODER.encode(data)));
      term.onBinary((data) => sendInput(Uint8Array.from(data, (ch) => ch.charCodeAt(0) & 0xff)));

      resizeObserver = new ResizeObserver(() => scheduleFit());
      resizeObserver.observe(container);

      ready = true;
      if (session.restored || session.status === 'closed') {
        term.write(
          `\x1b[2mRestored tab for ${session.hostName}${session.tmuxSession ? ` (tmux: ${session.tmuxSession})` : ''}.\r\nClick Reconnect above to open a new SSH session.\x1b[0m\r\n`
        );
      } else {
        await openPty(session.tmuxSession);
      }
      if (active && focused && keyboardFree()) term.focus();
    })().catch((err) => {
      // `terminal_open` itself failed (e.g. the session could not be spawned): no
      // PtyExited follows, so mark the tab failed here instead of leaving it hung.
      lastError.set(err instanceof Error ? err.message : String(err));
      sessions.setStatus(session.id, 'failed');
    });
  });

  onDestroy(() => {
    destroyed = true;
    connectGuard.invalidate();
    broadcastUnsub?.();
    if (scrollRaf !== undefined) {
      cancelAnimationFrame(scrollRaf);
      scrollRaf = undefined;
    }
    detachWebgl();
    themeUnsub?.();
    fontUnsub?.();
    resizeObserver?.disconnect();
    window.removeEventListener('mouseup', onMouseUp);
    container?.removeEventListener('contextmenu', onContextMenu);
    container?.removeEventListener('mousedown', onMouseDown, true);
    container?.removeEventListener('mouseup', onMiddleUp, true);
    container?.removeEventListener('auxclick', onMiddleUp, true);
    container?.removeEventListener('paste', onNativePaste, true);
    window.removeEventListener('keydown', onMenuKey, true);
    window.removeEventListener('mousedown', onMenuOutside, true);
    clearTimeout(toastTimer);
    // Idempotent: a remote-exit teardown already dropped this id backend-side (§3.4).
    if (termId != null) void terminalClose(termId).catch(() => {});
    term?.dispose();
    // Null it so a byte still in flight (destroyed-before-open race) can't write to
    // a disposed terminal — the channel callback's `if (!term)` guard then bails.
    term = undefined;
  });

  // Becoming visible: a hidden container measured 0, so refit and take focus. Also
  // when a dialog or the palette closes, and when the active tab is clicked again,
  // which moves focus to the tab without changing `active`. The keyboard check runs
  // in the frame, since a dialog can open before it.
  $effect(() => {
    if (!active) {
      menu = null;
      detachWebgl();
    } else if (ready) {
      attachWebgl();
    }
  });

  $effect(() => {
    if (active && ready) {
      void [$dialogs, $palette, $activeEntity, focused, paneStyle];
      requestAnimationFrame(() => {
        safeFit();
        // Only the focused pane takes keyboard focus so split panes don't steal focus.
        if (focused && keyboardFree()) {
          if (findOpen) findBar?.focus();
          else term?.focus();
        }
        syncScrolled();
      });
    }
  });
</script>

<!-- bg-surface fills behind the macOS traffic lights in single mode, or fills its split slot. -->
<!-- svelte-ignore a11y_no_static_element_interactions -->
<div
  class:hidden={!active}
  class="absolute overflow-hidden bg-surface flex flex-col"
  class:inset-0={!inSplit}
  class:rounded-lg={inSplit}
  class:border={inSplit}
  class:border-accent={inSplit && focused}
  class:border-default={inSplit && !focused}
  style={inSplit ? paneStyle : undefined}
  onmousedown={() => {
    if (inSplit && !focused) onFocusPane?.();
  }}
>
  {#if inSplit}
    <div
      class="flex shrink-0 items-center justify-between gap-2 border-b border-default bg-surface-raised/80 px-2.5 py-1 text-xs"
    >
      <div class="flex min-w-0 items-center gap-2">
        <span
          class="h-2 w-2 shrink-0 rounded-full"
          class:bg-status-ok={session.status === 'connected'}
          class:bg-status-crit={session.status === 'failed'}
          class:bg-status-off={session.status === 'closed'}
          class:bg-status-unknown={session.status === 'connecting' || session.status === 'unknown'}
        ></span>
        <span class="truncate font-medium text-fg">{session.hostName}</span>
        {#if session.tmuxSession}
          <span class="shrink-0 rounded bg-surface-inset px-1.5 py-0.5 font-mono text-[10px] text-muted">
            tmux:{session.tmuxSession}
          </span>
        {/if}
        {#if broadcastActive}
          <span class="shrink-0 rounded bg-status-warn/20 px-1.5 py-0.5 text-[10px] font-medium text-status-warn">
            BROADCAST
          </span>
        {/if}
      </div>
      <div class="flex shrink-0 items-center gap-1">
        {#if showReconnectBanner}
          <button
            type="button"
            class="rounded px-1.5 py-0.5 text-[11px] font-medium text-accent transition hover:bg-surface-inset"
            onclick={() => reconnectRunner?.()}
          >
            Reconnect
          </button>
        {/if}
        <button
          type="button"
          title="Close pane session"
          aria-label="Close {session.hostName}"
          class="rounded px-1.5 py-0.5 text-muted transition hover:bg-surface-inset hover:text-fg"
          onclick={() => requestCloseSession(session.id)}
        >
          ×
        </button>
      </div>
    </div>
  {/if}

  {#if showReconnectBanner}
    <div
      role="region"
      aria-label="Session reconnect controls"
      class="z-20 flex shrink-0 flex-wrap items-center justify-between gap-2 border-b border-default bg-surface-raised px-3 py-2 text-xs"
    >
      <div class="flex items-center gap-2">
        <span
          class="h-2 w-2 rounded-full"
          class:bg-status-crit={session.status === 'failed'}
          class:bg-status-off={session.status === 'closed'}
        ></span>
        <span class="font-medium text-fg">
          {#if session.restored}
            Restored tab ({session.hostName})
          {:else if session.status === 'failed'}
            Connection failed ({session.hostName})
          {:else}
            Session disconnected ({session.hostName})
          {/if}
        </span>
      </div>
      <div class="flex flex-wrap items-center gap-1.5">
        <button
          type="button"
          class="rounded-md bg-accent px-2.5 py-1 text-xs font-medium text-accent-fg transition hover:opacity-90"
          onclick={() => reconnectRunner?.()}
        >
          Reconnect
        </button>
        <input
          type="text"
          bind:value={tmuxInput}
          placeholder="tmux session (optional)"
          aria-label="tmux session name"
          class="w-36 rounded-md border border-default bg-surface-inset px-2 py-1 text-xs text-fg placeholder:text-muted focus:border-accent focus:outline-none"
          onkeydown={(e) => {
            if (e.key === 'Enter' && tmuxValid) {
              e.preventDefault();
              reconnectRunner?.(tmuxInput);
            }
          }}
        />
        <button
          type="button"
          disabled={!tmuxValid}
          title="Reconnect and attach or create this tmux session"
          class="rounded-md border border-default bg-surface px-2.5 py-1 text-xs font-medium text-fg transition hover:bg-surface-inset disabled:pointer-events-none disabled:opacity-40"
          onclick={() => reconnectRunner?.(tmuxInput)}
        >
          Reconnect + tmux
        </button>
        <button
          type="button"
          class="rounded-md px-2 py-1 text-xs text-muted transition hover:bg-surface-inset hover:text-fg"
          onclick={() => requestCloseSession(session.id)}
        >
          Close
        </button>
      </div>
    </div>
  {/if}

  <!-- Padding is applied here so FitAddon measures the correct terminal size. -->
  <div
    class="relative min-h-0 flex-1 w-full"
    style={inSplit ? 'padding: 0.35rem 0.45rem 0.5rem;' : 'padding: 0.5rem 0.5rem 0.75rem;'}
  >
    <div
      bind:this={container}
      class="h-full w-full"
      class:term-fade={scrolled}
    ></div>
  </div>
  {#if findOpen && searchAddon}
    <TerminalFind bind:this={findBar} search={searchAddon} seed={findSeed} onclose={closeFind} />
  {/if}
  {#if toast}
    <div
      role="status"
      class="pointer-events-none absolute bottom-6 right-6 rounded-full bg-surface-raised px-3 py-1.5 text-xs text-fg shadow-soft"
    >
      {toast}
    </div>
  {/if}
</div>

{#if menu}
  <div
    data-term-menu
    role="menu"
    aria-label="Terminal"
    class="fixed z-40 w-44 overflow-hidden rounded-xl border border-default bg-surface-raised py-1 text-sm shadow-soft"
    style="left: {menu.x}px; top: {menu.y}px;"
  >
    {@render menuItem('Copy', isMac ? '⌘C' : 'Ctrl+Shift+C', menu.hasSelection, () => menuAction('copy'))}
    {@render menuItem('Paste', isMac ? '⌘V' : 'Ctrl+Shift+V', true, () => menuAction('paste'))}
    <div class="my-1 border-t border-default"></div>
    {@render menuItem('Copy all', isMac ? '⇧⌘A' : 'Ctrl+Shift+A', true, () => menuAction('copyAll'))}
    {@render menuItem('Select all', '', true, () => menuAction('selectAll'))}
  </div>
{/if}

{#snippet menuItem(label: string, keys: string, enabled: boolean, run: () => void)}
  <button
    type="button"
    role="menuitem"
    disabled={!enabled}
    onclick={run}
    class="flex w-full items-center justify-between gap-3 px-3 py-1.5 text-left transition hover:bg-accent hover:text-accent-fg disabled:pointer-events-none disabled:opacity-40"
  >
    <span>{label}</span>
    {#if keys}<span class="text-xs opacity-60">{keys}</span>{/if}
  </button>
{/snippet}

{#if pendingPaste !== null}
  <Modal label="Confirm paste" onClose={() => (pendingPaste = null)}>
    <div class="p-5">
      <h2 class="text-sm font-semibold">Paste {lineCount(pendingPaste)} line{lineCount(pendingPaste) === 1 ? '' : 's'}?</h2>
      <p class="mt-1 text-xs text-muted">
        This text contains a line break, so the shell may run it as soon as it lands.
      </p>
      <pre
        class="mt-3 max-h-48 overflow-auto rounded-lg bg-surface-inset p-3 font-mono text-xs leading-relaxed">{pendingPaste.length > 4000
          ? pendingPaste.slice(0, 4000) + '\n…'
          : pendingPaste}</pre>
      <div class="mt-4 flex justify-end gap-2">
        <button
          type="button"
          class="rounded-full px-4 py-1.5 text-sm text-muted transition hover:bg-surface-inset hover:text-fg focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-focus"
          onclick={() => (pendingPaste = null)}
        >
          Cancel
        </button>
        <!-- svelte-ignore a11y_autofocus -->
        <button
          type="button"
          autofocus
          class="rounded-full bg-accent px-4 py-1.5 text-sm text-accent-fg transition hover:opacity-90 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-focus"
          onclick={confirmPaste}
        >
          Paste
        </button>
      </div>
    </div>
  </Modal>
{/if}

<style>
  /* Override body's optimizeLegibility/user-select:none inside xterm so kerning/ligatures
     never diverge from xterm's fixed cell grid and break wrapped-line selection (issue 164). */
  :global(.xterm),
  :global(.xterm .xterm-screen),
  :global(.xterm .xterm-rows) {
    text-rendering: auto;
    font-kerning: none;
    font-variant-ligatures: none;
    user-select: text;
    -webkit-user-select: text;
  }

  .term-fade {
    -webkit-mask-image: linear-gradient(
      to bottom,
      transparent,
      black 2.25rem
    );
    mask-image: linear-gradient(
      to bottom,
      transparent,
      black 2.25rem
    );
  }
</style>
