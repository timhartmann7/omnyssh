#!/usr/bin/env bash
# Keep packaging/winget/mwbreur.ValkyrieSSH.yaml pointed at the latest GitHub
# Release (issue #64). The winget manifest pins PackageVersion, InstallerUrl,
# ReleaseNotesUrl and InstallerSha256 to one release; every new tag would
# otherwise leave it stale. Run this after a release publishes, then commit.
#
# Usage:
#   bash scripts/winget-manifest.sh            # refresh the manifest in place
#   bash scripts/winget-manifest.sh --check    # exit 1 if stale (CI gate)
set -euo pipefail

REPO="mwbreur/ValkyrieSSH"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
MANIFEST="$ROOT/packaging/winget/mwbreur.ValkyrieSSH.yaml"
# Fixed asset name release.yml publishes (matrix.asset + "-setup.exe"); the
# README and install.sh address it by this exact name too.
ASSET="ValkyrieSSH-x86_64-setup.exe"

mode="${1:-refresh}"
case "$mode" in
  refresh|--check) ;;
  *) echo "usage: $0 [refresh|--check]" >&2; exit 2 ;;
esac

# Latest published release tag (v-prefixed) and the version without "v".
if command -v gh >/dev/null 2>&1; then
  tag=$(gh api "repos/$REPO/releases/latest" -q .tag_name)
else
  tag=$(curl -fsSL "https://api.github.com/repos/$REPO/releases/latest" |
        grep -o '"tag_name": *"[^"]*"' | head -1 | cut -d'"' -f4)
fi
[ -n "$tag" ] || { echo "winget-manifest: no published release found for $REPO" >&2; exit 1; }
version=${tag#v}

sha=$(curl -fsSL "https://github.com/$REPO/releases/download/$tag/SHA256SUMS" |
      awk -v a="$ASSET" '$2 == a { print $1 }')
[ -n "$sha" ] || { echo "winget-manifest: SHA256SUMS of $tag has no $ASSET" >&2; exit 1; }

cur_version=$(sed -n 's/^PackageVersion: //p' "$MANIFEST")
cur_sha=$(sed -n 's/^    InstallerSha256: //p' "$MANIFEST")

if [ "$mode" = "--check" ]; then
  if [ "$cur_version" = "$version" ] && [ "$cur_sha" = "$sha" ]; then
    echo "winget manifest current: $version ($sha)"
    exit 0
  fi
  {
    echo "::error file=packaging/winget/mwbreur.ValkyrieSSH.yaml::winget manifest stale" \
      "(manifest $cur_version, latest release $version) — run scripts/winget-manifest.sh and commit"
  } >&2
  exit 1
fi

sed -i \
  -e "s/^PackageVersion: .*/PackageVersion: $version/" \
  -e "s|^ReleaseNotesUrl: .*|ReleaseNotesUrl: https://github.com/$REPO/releases/tag/$tag|" \
  -e "s|^    InstallerUrl: .*|    InstallerUrl: https://github.com/$REPO/releases/download/$tag/$ASSET|" \
  -e "s/^    InstallerSha256: .*/    InstallerSha256: $sha/" \
  -e '/TODO(submitter)/d' \
  "$MANIFEST"

# Keep exactly one trailing newline (wingetvalidate is picky about nothing,
# but git diffs are cleaner and the old file shipped without one).
if [ -n "$(tail -c1 "$MANIFEST")" ]; then echo >> "$MANIFEST"; fi

echo "winget manifest refreshed: $version ($sha)"