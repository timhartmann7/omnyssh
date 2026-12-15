# Wrapped-line selection in the GUI terminal (issue #57)

This note records the investigation of issue #57 — "text selection glitches on wrapped
lines in GUI terminal" (upstream request omnyssh#164): selecting across visually
soft-wrapped rows misbehaves (copied text comes out wrong/truncated, and the highlight
does not follow the wrapped content), while single-row lines are fine.

## TL;DR

- Our copy pipeline is intact: `term.getSelection()` → optional trailing-space trim →
  native clipboard write (arboard). Nothing in ValkyrieSSH truncates or rewrites the
  selected text.
- xterm.js 6.0.0 (our pinned version) **does** implement soft-wrap joining in its
  selection serialization: rows flagged `isWrapped` are appended to the previous line
  instead of starting a new one.
- The remaining glitches trace to two **open upstream xterm.js defects** that cannot be
  fixed from our component without forking xterm:
  - [xtermjs/xterm.js#3482](https://github.com/xtermjs/xterm.js/issues/3482) —
    `isWrapped` isn't updated when a resize occurs. Stale wrap flags on scrollback make
    selection joins/highlight span the wrong rows after the window is resized.
  - [xtermjs/xterm.js#4000](https://github.com/xtermjs/xterm.js/issues/4000) —
    "Selection doesn't render correctly for ligatures (webgl only)". Our terminal tabs
    attach the WebGL renderer, so highlight rendering on wrapped lines with a
    ligature-capable font is affected there.
- Workarounds are listed at the bottom; regression tests now pin the wrapped-row join in
  our own Copy-all path (`bufferText`).

## How copying works in this app

`crates/valkyriessh-gui/ui/src/lib/screens/TerminalView.svelte`:

- **Copy** (Ctrl+Shift+C / Ctrl+Insert / context menu / copy-on-select) calls
  `term.getSelection()`, applies `trimCopied()` when the *Trim trailing whitespace*
  preference is on, and writes the result through the native Rust clipboard command
  (`commands/clipboard.rs`, arboard). The whole string is written — no length cap, no
  per-line rewriting — so our side cannot truncate.
- **Copy all** (Ctrl+Shift+A / context menu) reconstructs scrollback + screen with
  `bufferText(term.buffer.active)` (`screens/terminalInput.ts`), which joins rows whose
  `isWrapped` flag is set and starts a new line otherwise.
- The earlier #164 mitigation disables `optimizeLegibility`, kerning and ligatures inside
  `.xterm` so DOM-renderer glyph widths stay locked to xterm's cell grid. That fix covers
  the DOM renderer only (see #4000 below for WebGL).

## What xterm.js 6.0.0 does with wrapped selections (evidence)

From `@xterm/xterm@6.0.0`, `src/browser/services/SelectionService.ts` (`selectionText`,
what `Terminal.getSelection()` returns): it walks the selected buffer rows and for each
row appends the text to the previous result entry when `bufferLine.isWrapped` is set,
otherwise pushes a new entry; entries are joined with `\n` (or `\r\n` on Windows). So the
soft-wrap join itself is implemented upstream — a selection across a correctly flagged
wrapped line copies as one logical line.

Two properties of that implementation matter for expectations:

1. Every selected row is right-trimmed (`trimRight = true`) inside xterm *before* our
   own trim preference runs. With the default PuTTY-style preferences that is invisible;
   it means trailing spaces are never present in a selection copy regardless of the
   setting.
2. The join relies entirely on the `isWrapped` flags stored in the buffer, which xterm's
   reflow maintains on resize — imperfectly (defect #3482 below).

## Root causes of the reported glitch

### 1. Stale `isWrapped` flags after a resize — xtermjs/xterm.js#3482 (open)

The app refits the terminal whenever the window or tab layout changes (`FitAddon` →
`term.resize`), and xterm reflows scrollback on every column change. Upstream #3482
reports that `isWrapped` is not updated when a resize occurs — `_reflowLarger` skips
merging/clearing the wrapped-line group that holds the cursor, leaving stale flags (the
issue comments confirm it still reproduces on headless 6.x; related PRs #5810 and #6381
are open). After resizing, scrollback rows printed at the old width can claim — or deny —
a wrap relationship that no longer holds, so selecting across older output joins (or
splits) the wrong rows: copied text comes out merged/truncated relative to what is on
screen, and word/line selection highlights span the wrong visual rows. Single-row lines
are unaffected because no join decision is made for them — exactly the symptom split in
#57.

This cannot be fixed in our component: the flags live inside xterm's buffer/reflow, and
the public API exposes neither a re-wrap operation nor the reflow internals. A local
re-implementation of selection serialization would read the very same (possibly stale)
flags, so it cannot repair the damage either.

### 2. WebGL highlight rendering with ligatures — xtermjs/xterm.js#4000 (open)

"Highlight does not follow wrapped content" matches upstream #4000: selection rendering
is incorrect for ligatures in the WebGL renderer only. Active terminal tabs here attach
`WebglAddon` (`TerminalView.attachWebgl`), and glyph shaping under WebGL is xterm's own —
the #164 CSS mitigation (kerning/ligatures off) does not reach that path. With a
ligature-capable monospace font, the selection highlight on wrapped lines can visibly
detach from the glyphs.

## Why we did not replace `getSelection()` with custom serialization

Reimplementing clipboard serialization in `TerminalView` was considered and rejected on
evidence:

- It would duplicate xterm's row-join logic reading the same `isWrapped` flags, so it
  fixes neither #3482 (stale flags) nor #4000 (render-side highlight).
- It would additionally risk regressions in cases xterm handles internally that a local
  reimplementation must guess at: Alt-drag column (rectangular) selection mode and
  wide/combined character (CJK, emoji) column bookkeeping.
- Our side of the pipeline was verified clean end-to-end (selection → trim → arboard
  write), leaving nothing local to fix.

The honest resolution is therefore documentation plus workarounds, with regression tests
pinning the parts we own (`bufferText`, used by Copy all).

## Workarounds

1. **After resizing the window, don't select across primary-screen output that was
   printed before the resize** (#3482): its wrap flags may be stale. Re-run/reprint the
   command (or `clear` and re-emit) so the content wraps at the current width; selection
   in freshly printed output is reliable.
2. **Alt-screen TUI apps repaint on resize** (`less`, `vim`, `tmux`, `htop` receive
   SIGWINCH and redraw), so their selection stays consistent — if output was produced
   before a resize, page/scroll through it again in the app rather than selecting across
   the boundary.
3. **If the highlight detaches from wrapped glyphs**, switch to a ligature-free terminal
   font in Settings → Terminal (#121). This mirrors the DOM-renderer mitigation shipped
   for #164 and sidesteps #4000 under WebGL.
4. **For exact copies of large output, use Copy all** (Ctrl+Shift+A or the context menu):
   it reconstructs logical lines from the buffer with the same wrap flags — equally
   subject to #3482 on stale scrollback, but unaffected by any highlight-rendering glitch.

## Upstream tracking

- xtermjs/xterm.js#3482 (open) — stale `isWrapped` after resize; PRs #5810, #6381.
- xtermjs/xterm.js#4000 (open) — WebGL ligature selection rendering.
- Our pinned version: `@xterm/xterm` 6.0.0 (`crates/valkyriessh-gui/ui/package-lock.json`).

Re-check both issues when upgrading xterm; if either is fixed, the workarounds above can
be retired.