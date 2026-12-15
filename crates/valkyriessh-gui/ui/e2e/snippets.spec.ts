import { expect, test, type Page } from '@playwright/test';

// Snippets CRUD + execute-on-host (tech-gui.md §2.2). e2e runs against the static
// SPA; Tauri is absent, so we stub `__TAURI_INTERNALS__` at the boundary (§6.4). The
// stub is stateful: save/delete mutate an in-memory list that `list_snippets` reads
// back (so CRUD round-trips are observable), and `execute_snippet` delivers a
// `snippet-result` event per host through the same listener the app registers. A
// streaming run (`stream: true`, issue #153) additionally emits `snippet-output`
// lines tagged with its `run_id` before the result lands, and accepts
// `stop_snippet_run` by ending every pending host as "stopped by user".
const HOSTS = [
  { name: 'web-1', hostname: 'web-1.example.com', user: 'deploy', port: 22, tags: ['prod'], source: 'manual', hasKey: true, localForwards: [], tunnelAutostart: false, forwardAgent: false },
  { name: 'db-1', hostname: 'db-1.example.com', user: 'root', port: 22, tags: [], source: 'manual', hasKey: false, localForwards: [], tunnelAutostart: false, forwardAgent: false }
];

// Five hosts so the runner shows its search + quick select/deselect bar (#137),
// including a read-only host (must be skipped by Select all) and a production
// host (must still require the confirm checkbox).
const MANY_HOSTS = [
  ...HOSTS,
  { name: 'app-2', hostname: 'app-2.example.com', user: 'deploy', port: 22, tags: [], source: 'manual', hasKey: true, localForwards: [], tunnelAutostart: false, forwardAgent: false },
  { name: 'cache-1', hostname: 'cache-1.example.com', user: 'ops', port: 22, tags: [], source: 'manual', hasKey: true, localForwards: [], tunnelAutostart: false, forwardAgent: false },
  { name: 'ci-1', hostname: 'ci-1.example.com', user: 'ci', port: 22, tags: [], source: 'manual', hasKey: true, localForwards: [], tunnelAutostart: false, forwardAgent: false, readOnly: true },
  { name: 'prod-eu-1', hostname: 'prod-eu-1.example.com', user: 'root', port: 22, tags: [], source: 'manual', hasKey: true, localForwards: [], tunnelAutostart: false, forwardAgent: false, environment: 'production' }
];

const SNIPPETS = [
  { name: 'uptime', command: 'uptime -p', scope: 'global' },
  { name: 'restart-web', command: 'systemctl restart {{service}}', scope: 'global', params: ['service'] }
];

async function boot(page: Page, snippetsFixture = SNIPPETS, hostsFixture = HOSTS): Promise<void> {
  await page.addInitScript(
    ({ hosts, snippets }) => {
      let cbid = 0;
      const listeners: Record<string, number[]> = {};
      const state: {
        snippets: Array<Record<string, unknown>>;
        lastRunId: number;
        runs: Map<number, { pending: Set<string>; timers: number[]; snippetName: string }>;
      } = { snippets: [...snippets], lastRunId: 0, runs: new Map() };
      const win = window as unknown as Record<string, unknown>;

      function fire(event: string, payload: unknown): void {
        for (const id of listeners[event] ?? []) {
          const cb = win[`__cb${id}`] as ((e: unknown) => void) | undefined;
          cb?.({ event, id, payload });
        }
      }

      (win as { __TAURI_INTERNALS__: unknown }).__TAURI_INTERNALS__ = {
        invoke: (cmd: string, args: Record<string, unknown>) => {
          switch (cmd) {
            case 'list_hosts':
              return Promise.resolve(hosts);
            case 'list_snippets':
              // Return a fresh copy, as the real `list_snippets` (a freshly collected
              // Vec) does — a live-mutated reference wouldn't re-trigger the store.
              return Promise.resolve([...state.snippets]);
            case 'save_snippet': {
              const s = args.snippet as { name: string };
              const i = state.snippets.findIndex((x) => (x as { name: string }).name === s.name);
              if (i >= 0) state.snippets[i] = s;
              else state.snippets.push(s);
              return Promise.resolve(null);
            }
            case 'delete_snippet':
              state.snippets = state.snippets.filter((x) => (x as { name: string }).name !== args.name);
              return Promise.resolve(null);
            case 'execute_snippet': {
              const { snippetName, hostNames, stream } = args as {
                snippetName: string;
                hostNames: string[];
                stream?: boolean;
              };
              if (stream) {
                // A streaming run resolves slowly enough to observe live lines and
                // a stop; every timer is cancellable so the stop path wins the race.
                const runId = ++state.lastRunId;
                const timers: number[] = [];
                const pending = new Set(hostNames);
                state.runs.set(runId, { pending, timers, snippetName });
                let at = 150;
                for (const hostName of hostNames) {
                  for (const line of [`first line on ${hostName}`, `second line on ${hostName}`]) {
                    timers.push(
                      setTimeout(() => fire('snippet-output', { runId, hostName, snippetName, line }), at)
                    );
                    at += 75;
                  }
                  timers.push(
                    setTimeout(() => {
                      pending.delete(hostName);
                      fire('snippet-result', { hostName, snippetName, ok: true, output: `output from ${hostName}` });
                    }, 2500)
                  );
                }
                return Promise.resolve(runId);
              }
              setTimeout(() => {
                for (const hostName of hostNames) {
                  fire('snippet-result', { hostName, snippetName, ok: true, output: `output from ${hostName}` });
                }
              }, 0);
              return Promise.resolve(null);
            }
            case 'stop_snippet_run': {
              const run = state.runs.get(args.runId as number);
              if (run) {
                for (const t of run.timers) clearTimeout(t);
                state.runs.delete(args.runId as number);
                for (const hostName of run.pending) {
                  setTimeout(() =>
                    fire('snippet-result', { hostName, snippetName: run.snippetName, ok: true, output: 'stopped by user' }), 50);
                }
              }
              return Promise.resolve(null);
            }
            case 'plugin:event|listen': {
              const { event, handler } = args as { event: string; handler: number };
              (listeners[event] ||= []).push(handler);
              return Promise.resolve(cbid);
            }
            default:
              return Promise.resolve(null);
          }
        },
        transformCallback: (cb: unknown) => {
          const id = ++cbid;
          win[`__cb${id}`] = cb;
          return id;
        }
      };
    },
    { hosts: hostsFixture, snippets: snippetsFixture }
  );
  await page.goto('/');
  // The status-bar total confirms the app booted and `list_hosts` resolved.
  await expect(page.getByText(`${hostsFixture.length} hosts`)).toBeVisible();
  await page.getByRole('button', { name: 'Snippets', exact: true }).click();
  // The Snippets screen loads its list on mount.
  await expect(page.getByRole('heading', { name: 'Snippets' })).toBeVisible();
}

test('lists the saved snippets', async ({ page }) => {
  await boot(page);
  await expect(page.getByText('uptime', { exact: true })).toBeVisible();
  await expect(page.getByText('systemctl restart {{service}}')).toBeVisible();
});

test('executes a snippet on a chosen host and shows the per-host result', async ({ page }) => {
  await boot(page);

  await page.getByRole('button', { name: 'Run uptime' }).click();
  const runner = page.getByRole('dialog', { name: 'Run snippet' });
  await expect(runner).toBeVisible();

  await runner.getByRole('checkbox', { name: 'web-1' }).click();
  await runner.getByRole('button', { name: /Run on 1 host/ }).click();

  const results = page.getByRole('dialog', { name: 'Snippet results' });
  await expect(results).toBeVisible();
  await expect(results.getByText('web-1', { exact: true })).toBeVisible();
  await expect(results.getByText('output from web-1')).toBeVisible();
});

test('streaming shows completed lines live and Stop ends the run (issue #153)', async ({ page }) => {
  await boot(page);
  await page.getByRole('button', { name: 'Run uptime' }).click();
  const runner = page.getByRole('dialog', { name: 'Run snippet' });
  // Live streaming is on by default.
  await expect(runner.getByLabel(/Stream output live/)).toBeChecked();
  await runner.getByRole('checkbox', { name: 'web-1' }).click();
  await runner.getByRole('button', { name: /Run on 1 host/ }).click();

  const results = page.getByRole('dialog', { name: 'Snippet results' });
  await expect(results.getByText('Running…')).toBeVisible();
  // Completed lines land live under the pending entry, before any result arrives.
  await expect(results.getByText('first line on web-1')).toBeVisible();
  await expect(results.getByText('second line on web-1')).toBeVisible();

  const stop = results.getByRole('button', { name: 'Stop' });
  await expect(stop).toBeEnabled();
  await stop.click();

  // The stopped run is reported back as a normal result: the live view is replaced
  // by the final output and nothing stays pending.
  await expect(results.getByText('stopped by user')).toBeVisible();
  await expect(results.getByText('Running…')).toHaveCount(0);
  await expect(results.getByText('first line on web-1')).toHaveCount(0);
});

test('a non-streaming run offers no Stop', async ({ page }) => {
  await boot(page);
  await page.getByRole('button', { name: 'Run uptime' }).click();
  const runner = page.getByRole('dialog', { name: 'Run snippet' });
  await runner.getByLabel(/Stream output live/).uncheck();
  await runner.getByRole('checkbox', { name: 'web-1' }).click();
  await runner.getByRole('button', { name: /Run on 1 host/ }).click();

  const results = page.getByRole('dialog', { name: 'Snippet results' });
  await expect(results.getByText('output from web-1')).toBeVisible();
  await expect(results.getByRole('button', { name: 'Stop' })).toHaveCount(0);
});

test('prompts for declared params before executing', async ({ page }) => {
  await boot(page);

  await page.getByRole('button', { name: 'Run restart-web' }).click();
  const runner = page.getByRole('dialog', { name: 'Run snippet' });
  await expect(runner).toBeVisible();

  // The declared param is prompted for.
  const param = runner.getByRole('textbox');
  await expect(param).toBeVisible();
  await param.fill('nginx');

  await runner.getByRole('checkbox', { name: 'db-1' }).click();
  await runner.getByRole('button', { name: /Run on 1 host/ }).click();

  const results = page.getByRole('dialog', { name: 'Snippet results' });
  await expect(results.getByText('output from db-1')).toBeVisible();
});

test('adds a snippet and it appears in the list', async ({ page }) => {
  await boot(page);

  await page.getByRole('button', { name: 'New snippet' }).click();
  const editor = page.getByRole('dialog', { name: 'New snippet' });
  await expect(editor).toBeVisible();

  await editor.getByLabel('Name', { exact: true }).fill('greet');
  await editor.getByLabel('Command', { exact: true }).fill('echo hi');
  await editor.getByRole('button', { name: 'Add snippet' }).click();

  await expect(page.getByRole('dialog')).toHaveCount(0);
  await expect(page.getByText('greet', { exact: true })).toBeVisible();
});

test('deletes a snippet after confirmation', async ({ page }) => {
  await boot(page);
  await expect(page.getByText('uptime', { exact: true })).toBeVisible();

  await page.getByRole('button', { name: 'Delete uptime' }).click();
  const confirm = page.getByRole('dialog', { name: 'Delete snippet' });
  await expect(confirm).toBeVisible();
  await confirm.getByRole('button', { name: 'Delete', exact: true }).click();

  await expect(page.getByText('uptime', { exact: true })).toHaveCount(0);
});

test('rejects a new snippet whose name already exists', async ({ page }) => {
  await boot(page);

  await page.getByRole('button', { name: 'New snippet' }).click();
  const editor = page.getByRole('dialog', { name: 'New snippet' });
  await editor.getByLabel('Name', { exact: true }).fill('uptime');
  await editor.getByLabel('Command', { exact: true }).fill('whoami');
  await editor.getByRole('button', { name: 'Add snippet' }).click();

  // The editor stays open with an inline error rather than clobbering the existing one.
  await expect(editor).toBeVisible();
  await expect(editor.getByText('A snippet named "uptime" already exists')).toBeVisible();
});

test('renders duplicate-named snippets without crashing (core never dedups names)', async ({
  page
}) => {
  await boot(page, [
    { name: 'deploy', command: 'git pull', scope: 'global' },
    { name: 'deploy', command: 'systemctl restart app', scope: 'global' }
  ]);

  // A name-keyed each would throw and blank the screen; both rows must render.
  await expect(page.getByText('git pull')).toBeVisible();
  await expect(page.getByText('systemctl restart app')).toBeVisible();
});

test('renders a snippet with a repeated tag (nothing dedups tags)', async ({ page }) => {
  await boot(page, [{ name: 'backup', command: 'pg_dump app', scope: 'global', tags: ['db', 'db'] }]);

  await expect(page.getByText('pg_dump app')).toBeVisible();
  await expect(page.getByText('db', { exact: true })).toHaveCount(2);
});

test('lists a shared host name once in the runner, as the host a run uses', async ({ page }) => {
  const twin = { ...HOSTS[0], hostname: 'web-1b.example.com', user: 'admin' };
  await boot(page, SNIPPETS, [...HOSTS, twin]);

  await page.getByRole('button', { name: 'Run uptime' }).click();
  const runner = page.getByRole('dialog', { name: 'Run snippet' });
  const web = runner.getByRole('checkbox', { name: 'web-1' });
  await expect(web).toHaveCount(1);
  await expect(web).toContainText('deploy@web-1.example.com');
  await web.click();
  await expect(web).toHaveAttribute('aria-checked', 'true');
  await expect(runner.getByText('Run on 1 of 2')).toBeVisible();
});

test('select all picks the visible hosts and skips read-only ones (#137)', async ({ page }) => {
  await boot(page, SNIPPETS, MANY_HOSTS);
  await page.getByRole('button', { name: 'Run uptime' }).click();
  const runner = page.getByRole('dialog', { name: 'Run snippet' });

  // exact: "Select all" would also match "Deselect all" (strict-mode violation).
  await runner.getByRole('button', { name: 'Select all', exact: true }).click();

  // ci-1 is read-only: Select all must not offer it (it would block the run).
  await expect(runner.getByRole('checkbox', { name: 'web-1' })).toHaveAttribute('aria-checked', 'true');
  await expect(runner.getByRole('checkbox', { name: 'ci-1' })).toHaveAttribute('aria-checked', 'false');
  // prod-eu-1 IS selectable, but the production confirm gate stays authoritative.
  await expect(runner.getByRole('checkbox', { name: 'prod-eu-1' })).toHaveAttribute('aria-checked', 'true');
  await expect(runner.getByText('Run on 5 of 6')).toBeVisible();
  await expect(runner.getByRole('button', { name: /Run on 5 hosts/ })).toBeDisabled();
  // Confirming production unlocks the run without touching read-only semantics.
  await runner.getByLabel(/I confirm running/).check();
  await expect(runner.getByRole('button', { name: /Run on 5 hosts/ })).toBeEnabled();
});

test('deselect all clears the selection including filtered-out hosts (#137)', async ({ page }) => {
  await boot(page, SNIPPETS, MANY_HOSTS);
  await page.getByRole('button', { name: 'Run uptime' }).click();
  const runner = page.getByRole('dialog', { name: 'Run snippet' });

  // exact: "Select all" would also match "Deselect all" (strict-mode violation).
  await runner.getByRole('button', { name: 'Select all', exact: true }).click();
  await expect(runner.getByText('Run on 5 of 6')).toBeVisible();

  // Filter to one host, then deselect all: hosts hidden by the filter are cleared too.
  await runner.getByLabel('Filter hosts').fill('web');
  await expect(runner.getByRole('checkbox', { name: 'db-1' })).toHaveCount(0);
  await runner.getByRole('button', { name: 'Deselect all' }).click();
  await expect(runner.getByText('Run on 0 of 6')).toBeVisible();
});

test('search filters the host list case-insensitively (#137)', async ({ page }) => {
  await boot(page, SNIPPETS, MANY_HOSTS);
  await page.getByRole('button', { name: 'Run uptime' }).click();
  const runner = page.getByRole('dialog', { name: 'Run snippet' });

  await runner.getByLabel('Filter hosts').fill('WEB');
  await expect(runner.getByRole('checkbox', { name: 'web-1' })).toBeVisible();
  await expect(runner.getByRole('checkbox', { name: 'db-1' })).toHaveCount(0);
  await expect(runner.getByRole('checkbox', { name: 'ci-1' })).toHaveCount(0);

  // A query matching nothing shows the empty-state hint, not a blank list.
  await runner.getByLabel('Filter hosts').fill('zzz');
  await expect(runner.getByText(/No hosts match/)).toBeVisible();
});
