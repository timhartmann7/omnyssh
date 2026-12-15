# ValkyrieSSH on Linux Wayland

Notes for running the desktop app under native Wayland (GNOME, KDE Plasma), covering
the two decoration bugs inherited from OmnySSH (#146 — GNOME titlebar not themed;
#120 — KWin window buttons dead until maximized) and the WebKit DMABUF crash class (#86).

## Window decorations: what changed and why

The app runs on **Tauri 2.12 / wry 0.57 / tao 0.37** (pinned in `Cargo.lock`). Up to
tao 0.35, every Wayland window got a client-side-decoration GTK `HeaderBar` that Tao
installed unconditionally, with its own hardcoded button layout
(`menu:minimize,maximize,close`). That produced both reported bugs:

- **GNOME (#146):** the forced header bar ignored the system theme and the desktop's
  window-button settings, so the titlebar looked foreign next to native apps.
- **KDE Plasma (#120):** the CSD titlebar's hit areas misbehaved on KWin — minimize /
  maximize / close did nothing (and showed no hover state) until the window was
  maximized once.

The upstream fix landed in tao 0.36 ([tauri-apps/tao#1218](https://github.com/tauri-apps/tao/pull/1218)).
On tao 0.37 — what this fork builds against — a decorated window keeps **server-side
decorations**: the compositor (Mutter, KWin, …) draws the titlebar with its own theme
and button configuration. Tao only falls back to CSD when an app explicitly disables
decorations (`with_decorations(false)`), which ValkyrieSSH never does.

So on any current build, both #146 and #120 are gone by virtue of the dependency
update; no workaround code is needed, and none is shipped here. The startup log line
(`ValkyrieSSH: running on Wayland (wayland-0)` vs `X11/XWayland`) tells you which
backend a bug report was filed against.

## If a compositor still misbehaves

Force the X11 backend through XWayland — this is what the issue reporters used to get
correct decorations:

```sh
GDK_BACKEND=x11 valkyriessh
```

Everything below still applies under XWayland except native-scaled Wayland specifics.

## WebKit DMABUF crashes (#86, and the crash noted in #120)

On some driver/compositor combinations (NVIDIA + KDE Plasma 6.x reported) WebKit's
DMA-BUF renderer kills the webview with `Gdk-Message: Error 71 (Protocol error)`
right after the window appears. Release builds of ValkyrieSSH already handle this: if
the interface never loads within the startup deadline, the app re-execs itself once
with `WEBKIT_DISABLE_DMABUF_RENDERER=1` (software rendering) — see
`exec_software_render_retry` in `crates/valkyriessh-gui/src/main.rs`. To opt out of
the retry or set it manually:

```sh
WEBKIT_DISABLE_DMABUF_RENDERER=1 valkyriessh   # always software-render
WEBKIT_DISABLE_DMABUF_RENDERER=0 valkyriessh   # force the DMABUF renderer (and disable the auto-retry)
```

## Verifying which backend you are on

- `WAYLAND_DISPLAY` set (e.g. `wayland-0`) and `XDG_SESSION_TYPE=wayland`: native Wayland.
- Neither set, or `GDK_BACKEND=x11`: XWayland.
- The startup stderr line printed by the app states the backend it detected.