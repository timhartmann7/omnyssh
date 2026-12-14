import { fileURLToPath } from 'node:url';
import { sveltekit } from '@sveltejs/kit/vite';
import adapter from '@sveltejs/adapter-static';
import { defineConfig } from 'vite';

// Fixed dev port matches tauri.conf.json devUrl so `cargo tauri dev` finds it.
// SvelteKit 3: config lives in the sveltekit() plugin (svelte.config.js is no longer read).
export default defineConfig({
  plugins: [
    sveltekit({
      // SPA: Tauri serves static assets, no Node server (tech-gui.md §3.5).
      adapter: adapter({ fallback: 'index.html' }),
      alias: { '#lib': fileURLToPath(new URL('./src/lib', import.meta.url)) }
    })
  ],
  clearScreen: false,
  server: { port: 5173, strictPort: true },
  build: { target: 'esnext' }
});
