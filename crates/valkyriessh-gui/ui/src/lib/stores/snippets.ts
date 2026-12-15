import { writable } from 'svelte/store';
import type { SnippetDto, SnippetOutput, SnippetResult } from '#lib/bindings';

// Saved snippets, mirroring `snippets.toml` (tech-gui.md §2.2). Refreshed from
// `list_snippets` after every mutation so the store never drifts from the shared
// on-disk source of truth (the same file the TUI reads/writes).
export const snippets = writable<SnippetDto[]>([]);

/** One target host's slot in a running snippet's results panel. */
export interface SnippetResultEntry {
  hostName: string;
  /** True until the host's `snippet-result` arrives. */
  pending: boolean;
  ok: boolean;
  output: string;
  /** Completed stdout lines streamed so far (streaming runs only, issue #153);
   *  absent on non-streaming entries and dropped when the final result lands. */
  lines?: string[];
}

/** The in-flight (or just-finished) execution the results panel renders. */
export interface SnippetRun {
  snippetName: string;
  entries: SnippetResultEntry[];
  /** The panel was closed with hosts still running: kept, out of sight, so a quit
   *  still asks about it, and dropped once the last host reports. */
  dismissed?: boolean;
  /** True when the run goes through `exec_stream`: entries accumulate live lines. */
  streaming?: boolean;
  /** The backend run id from `execute_snippet`, attached once the command resolves;
   *  streamed lines are matched against it so concurrent runs never interleave. */
  runId?: number | null;
}

// The active execution, or null when there is none (tech-gui.md §2.2).
export const snippetRun = writable<SnippetRun | null>(null);

// A dismissed run has nothing left to show once no host is pending.
function settle(run: SnippetRun): SnippetRun | null {
  return run.dismissed && !run.entries.some((e) => e.pending) ? null : run;
}

/** Live-line cap per host, so a runaway command cannot grow the panel without bound.
 *  The final `snippet-result` carries the complete output anyway. */
export const MAX_LIVE_LINES = 1000;

/** Seed a run with one pending entry per target host — called the moment execute
 *  fires, so every host shows as pending before its result streams back. With
 *  `streaming`, entries also collect live `snippet-output` lines while pending. */
export function beginRun(snippetName: string, hostNames: string[], streaming = false): void {
  snippetRun.set({
    snippetName,
    entries: hostNames.map((hostName) => ({ hostName, pending: true, ok: false, output: '' })),
    ...(streaming ? { streaming: true } : {})
  });
}

/** Record the backend run id once `execute_snippet` resolves. Lines that arrive
 *  before this (a race window narrower than any SSH connect) are ignored; the final
 *  result still carries the full output, so nothing is lost — only briefly unseen. */
export function attachRunId(runId: number): void {
  snippetRun.update((run) => (run ? { ...run, runId } : run));
}

/** Dismiss the results panel. The core keeps running whatever is still pending. */
export function clearRun(): void {
  snippetRun.update((run) => (run ? settle({ ...run, dismissed: true }) : run));
}

/** Mark every still-pending entry of the active run as failed. Used when the execute
 *  command itself rejects, so no per-host results will arrive and the panel would
 *  otherwise stay stuck on "Running…". */
export function failPendingRun(errorMessage: string): void {
  snippetRun.update((run) =>
    run
      ? settle({
          ...run,
          entries: run.entries.map((e) =>
            e.pending ? { hostName: e.hostName, pending: false, ok: false, output: errorMessage } : e
          )
        })
      : run
  );
}

/** Fold a `snippet-result` into the active run, filling the matching host's entry.
 *  A result for a different snippet (name mismatch) or a host not in the run is
 *  ignored. A late result from a prior run of the *same* snippet+host can still land
 *  (the event carries no run id, §4.3) — harmless, as it re-reports the same command
 *  on the same host. Pure, so the router and the tests share one definition. */
export function reduceRunResult(run: SnippetRun | null, payload: SnippetResult): SnippetRun | null {
  if (!run || run.snippetName !== payload.snippetName) return run;
  return settle({
    ...run,
    entries: run.entries.map((e) =>
      e.hostName === payload.hostName
        ? { hostName: e.hostName, pending: false, ok: payload.ok, output: payload.output }
        : e
    )
  });
}

/** Fold a `snippet-output` line into the active streaming run. Only lines whose
 *  `runId` matches the attached one land — concurrent runs of the same snippet
 *  never interleave (issue #153). The entry stays pending; the final result closes
 *  it and replaces whatever was streamed with the complete output. Pure, so the
 *  router and the tests share one definition. */
export function reduceRunOutput(run: SnippetRun | null, payload: SnippetOutput): SnippetRun | null {
  if (!run || !run.streaming) return run;
  if (run.snippetName !== payload.snippetName) return run;
  if (run.runId == null || payload.runId !== run.runId) return run;
  let matched = false;
  const entries = run.entries.map((e) => {
    if (e.hostName !== payload.hostName || !e.pending) return e;
    matched = true;
    const lines = [...(e.lines ?? []), payload.line];
    // Keep the tail: a live view of a long command is what matters, not its head.
    return { ...e, lines: lines.length > MAX_LIVE_LINES ? lines.slice(-MAX_LIVE_LINES) : lines };
  });
  return matched ? { ...run, entries } : run;
}
