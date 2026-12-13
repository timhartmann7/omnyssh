import { beforeEach, describe, expect, it } from 'vitest';
import {
  clampRatio,
  emitBroadcast,
  paneCount,
  subscribeBroadcast,
  workspaceLayout
} from './workspaceLayout';

describe('workspaceLayout', () => {
  beforeEach(() => {
    workspaceLayout.setMode('single', null);
    workspaceLayout.assignPane(0, null);
    workspaceLayout.assignPane(1, null);
    workspaceLayout.assignPane(2, null);
    workspaceLayout.assignPane(3, null);
    workspaceLayout.setSplitRatio(0.5);
    workspaceLayout.setBroadcast(false);
  });

  it('reports correct pane counts per layout mode', () => {
    expect(paneCount('single')).toBe(1);
    expect(paneCount('side-by-side')).toBe(2);
    expect(paneCount('stacked')).toBe(2);
    expect(paneCount('grid')).toBe(4);
  });

  it('clamps split ratios between 0.2 and 0.8', () => {
    expect(clampRatio(0.05)).toBe(0.2);
    expect(clampRatio(0.95)).toBe(0.8);
    expect(clampRatio(0.6)).toBe(0.6);
    expect(clampRatio(Number.NaN)).toBe(0.5);
  });

  it('places newly activated sessions into empty panes in split mode without clobbering siblings', () => {
    workspaceLayout.setMode('side-by-side', 10);
    workspaceLayout.onSessionActivated(20);
    const state = workspaceLayout.get();
    expect(state.panes[0]).toBe(10);
    expect(state.panes[1]).toBe(20);
    expect(state.focusedPane).toBe(1);

    // Focusing an already-visible session focuses its existing pane.
    workspaceLayout.onSessionActivated(10);
    expect(workspaceLayout.get().focusedPane).toBe(0);
  });

  it('prevents assigning the same session to two panes simultaneously', () => {
    workspaceLayout.setMode('side-by-side', 10);
    workspaceLayout.assignPane(1, 10);
    const state = workspaceLayout.get();
    expect(state.panes[0]).toBeNull();
    expect(state.panes[1]).toBe(10);
  });

  it('keeps broadcast off in single mode and disables broadcast when closing leaves <2 panes', () => {
    workspaceLayout.setBroadcast(true);
    expect(workspaceLayout.get().broadcast).toBe(false);

    workspaceLayout.setMode('side-by-side', 10);
    workspaceLayout.onSessionActivated(20);
    workspaceLayout.toggleBroadcast();
    expect(workspaceLayout.get().broadcast).toBe(true);

    // Closing pane 1 clears only pane 1 and turns broadcast off.
    workspaceLayout.onSessionClosed(20);
    const state = workspaceLayout.get();
    expect(state.panes[0]).toBe(10);
    expect(state.panes[1]).toBeNull();
    expect(state.broadcast).toBe(false);
  });

  it('delivers broadcast bytes to subscribers and cleans up on unsubscribe', () => {
    const received: number[] = [];
    const off = subscribeBroadcast((sender, bytes) => {
      received.push(sender, bytes.length);
    });
    emitBroadcast(7, new Uint8Array([65, 66]));
    expect(received).toEqual([7, 2]);
    off();
    emitBroadcast(7, new Uint8Array([67]));
    expect(received).toEqual([7, 2]);
  });
});
