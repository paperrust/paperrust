#!/usr/bin/env bash
# Package gate for the Umbrel app: refuses a package that cannot be installed.
#
#   packaging/stores/umbrel/check-package.sh            # checks packaging/stores/umbrel/paperrust
#   packaging/stores/umbrel/check-package.sh <app-dir>  # e.g. the copy in the umbrel-apps fork
#
# Run it after pin-digests.sh and before copying the folder into the umbrel-apps fork. The tree in
# this repository carries all-zero placeholder digests until a release is pinned, so the gate fails
# here on purpose: the placeholders must never reach a store submission.
# Offline: reads the two files only, no registry access.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
APP="${1:-$HERE/paperrust}"
COMPOSE="$APP/docker-compose.yml"
MANIFEST="$APP/umbrel-app.yml"
fail=0
err() {
	echo "check-package: $*" >&2
	fail=1
}

[[ -f "$COMPOSE" ]] || { echo "check-package: $COMPOSE missing" >&2; exit 1; }
[[ -f "$MANIFEST" ]] || { echo "check-package: $MANIFEST missing" >&2; exit 1; }

images=0
while IFS= read -r line; do
	ref="${line#*image:}"
	ref="${ref//[[:space:]]/}"
	images=$((images + 1))
	if [[ ! "$ref" =~ ^[^@]+:[^@:/]+@sha256:[0-9a-f]{64}$ ]]; then
		err "image is not pinned as name:tag@sha256:<digest>: $ref"
		continue
	fi
	if [[ "$ref" =~ @sha256:0{64}$ ]]; then
		err "placeholder digest (run pin-digests.sh <version> first): $ref"
	fi
done < <(grep -E '^[[:space:]]*image:' "$COMPOSE")
((images >= 2)) || err "expected at least two images (db, web) in $COMPOSE, found $images"

# The PaperRust image tag and the app version must name the same release.
version="$(sed -n -E 's/^version: "(.*)"$/\1/p' "$MANIFEST" | head -n1)"
[[ -n "$version" ]] || err "version missing in $MANIFEST"
if [[ -n "$version" ]] && ! grep -Eq "^[[:space:]]*image:.*/paperrust:${version//./\\.}@sha256:" "$COMPOSE"; then
	err "no paperrust image with tag $version (umbrel-app.yml version) in $COMPOSE"
fi

if ((fail)); then
	echo "check-package: FAILED - this package must not be submitted or installed" >&2
	exit 1
fi
echo "check-package: ok ($images pinned images, version $version)"
