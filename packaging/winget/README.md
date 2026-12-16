# Winget packaging (issue #64)

`mwbreur.ValkyrieSSH.yaml` is a winget *installer* manifest for the NSIS
setup exe that `release.yml` publishes (`ValkyrieSSH-x86_64-setup.exe`).
It is the source of truth for a future submission to
[microsoft/winget-pkgs](https://github.com/microsoft/winget-pkgs).

## Keeping it current

After every release publishes, refresh the manifest from the release assets:

```sh
bash scripts/winget-manifest.sh          # rewrites version, URLs and sha256
bash scripts/winget-manifest.sh --check  # CI gate: exit 1 when stale
```

`.github/workflows/winget-manifest.yml` runs the check on `release: published`
(and on manual dispatch). It only checks — refreshing stays a deliberate,
committed step.

## Submitting to winget-pkgs (still open work)

winget requires one PR per version under this layout:

```
manifests/m/mwbreur/ValkyrieSSH/2.7.1/
  mwbreur.ValkyrieSSH.installer.yaml      # identity, description, Installers block
  mwbreur.ValkyrieSSH.locale.en-US.yaml   # the locale fields (can be split out)
```

Steps:

1. Fork `microsoft/winget-pkgs`, create the version folder above from this file
   (`wingetcreate new https://github.com/mwbreur/ValkyrieSSH/releases/download/v2.7.1/ValkyrieSSH-x86_64-setup.exe`
   splits/validates it automatically if you prefer that route).
2. Run `winget validate --manifest <folder>` (or let the CI bots do it).
3. Open the PR; the winget-pkgs validation pipeline runs automated checks, a
   reviewer may request changes, then it merges and `winget install ValkyrieSSH`
   works after propagation (~hours to a day).
4. For each future release: tag → release publishes → CI check goes red →
   run `scripts/winget-manifest.sh`, commit, submit a new version-folder PR.

The PackageIdentifier `mwbreur.ValkyrieSSH` must stay stable across versions;
only the version folder and manifest contents change.