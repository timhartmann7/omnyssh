# Fedora COPR build notes (issue #65)

The spec in this directory (`valkyriessh.spec`) builds the ValkyrieSSH Tauri GUI
from the GitHub source archive so Fedora users can `dnf install valkyriessh-gui`
and receive updates via `dnf upgrade` from COPR.

## One-time COPR setup

```bash
# copr CLI: pip install copr-cli  (or dnf install python3-copr)
copr create --disable-net-default mwbreur ValkyrieSSH   # project name; adjust to taste
```

Then add the spec as the only source via the web UI or:

```bash
copr edit -a valkyriessh.spec mwbreur/ValkyrieSSH
```

## Building a release in COPR

COPR builds either from an attached SCM or from uploaded sources. Recommended loop:

1. Tag and publish the GitHub release (existing Tauri bundle pipeline).
2. Bump `Version` in `valkyriessh.spec` and add a `%changelog` entry.
3. Trigger a build:

```bash
# Project attached to GitHub SCM (recommended — rebuilds on push/tag):
copr build mwbreur/ValkyrieSSH

# Or upload sources manually per release:
tar czf valkyriessh-2.6.2.tar.gz --transform 's,^,ValkyrieSSH-v2.6.2/,' .
copr build mwbreur/ValkyrieSSH --source valkyriessh-2.6.2.tar.gz packaging/fedora/valkyriessh.spec
```

**Verify on the first build:**

- `npm ci` needs network inside mock (COPR default: yes). If blocked, vendor
  `crates/valkyriessh-gui/ui/node_modules` or pre-build `ui/build`.
- Fedora's `rust`/`cargo` must satisfy MSRV 1.89 (workspace Cargo.toml
  `rust-version`; there is no rust-toolchain file). On older Fedoras, enable a
  newer rust via a module or build in a container with `mock --chroot=...`.
- The desktop file is generated inline in `%install` (the repo ships none);
  add an icon to `%{_datadir}/icons/hicolor` once one exists.

## Local sanity check (optional, not required by CI)

```bash
rpmspec --parse packaging/fedora/valkyriessh.spec   # syntax only
mock -r fedora-rawhide-x86_64 --spec packaging/fedora/valkyriessh.spec
```

Neither `rpmspec` nor `mock` is installed in the dev environment used for this
change, so the spec was reviewed by hand instead.