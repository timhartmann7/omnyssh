import { get, writable } from "svelte/store";
import type { ConfirmationsConfigDto } from "#lib/bindings";
import { loadConfirmationsConfig } from "#lib/ipc/commands";

// Confirmation preferences (issue #141): whether closing a terminal tab with a
// live session asks first. Mirrors the generalConfig store shape — one cached
// load, in-place set after a save.
const config = writable<ConfirmationsConfigDto | null>(null);

let loading: Promise<ConfirmationsConfigDto> | null = null;

export const confirmationsStore = {
  subscribe: config.subscribe,

  get value(): ConfirmationsConfigDto | null {
    return get(config);
  },

  async load(): Promise<ConfirmationsConfigDto> {
    const current = get(config);
    if (current) return current;
    if (loading) return loading;

    loading = loadConfirmationsConfig();
    try {
      const next = await loading;
      config.set(next);
      return next;
    } finally {
      loading = null;
    }
  },

  set(next: ConfirmationsConfigDto): void {
    config.set(next);
  },
};