import { defineConfig, devices } from '@playwright/test';

// e2e runs against the built static SPA (adapter-static) served by `vite preview`,
// which matches how Tauri serves the bundle (tech-gui.md §6.4). Tauri APIs are absent
// off-runtime, so flows exercise the localStorage-mirrored persistence; the single
// bundle-level launch smoke (tauri-driver) is reserved for Stage 5.
export default defineConfig({
  testDir: './e2e',
  fullyParallel: true,
  forbidOnly: !!process.env.CI,
  retries: process.env.CI ? 1 : 0,
  reporter: 'list',
  use: { baseURL: 'http://localhost:4173', trace: 'on-first-retry' },
  projects: [
    {
      name: 'chromium',
      use: {
        ...devices['Desktop Chrome'],
        // xterm's WebGL renderer (attached for the active tab since v2.4.2) renders to a
        // canvas and removes the .xterm-rows DOM the e2e specs assert text in. Headless
        // Chromium still offers SwiftShader WebGL, so disable it here: the app's
        // webglUnsupported fallback keeps the DOM renderer, which is the path GPU-less
        // environments ship anyway.
        launchOptions: { args: ['--disable-webgl'] }
      }
    }
  ],
  webServer: {
    command: 'npm run build && npm run preview -- --port 4173 --strictPort',
    url: 'http://localhost:4173',
    reuseExistingServer: !process.env.CI,
    timeout: 120_000
  }
});
