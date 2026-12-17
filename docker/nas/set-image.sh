#!/usr/bin/env bash
# Sets the image name in all NAS templates (docker/nas/**) at once – only needed for a self-built
# image in your own registry.
#
#   docker/nas/set-image.sh ghcr.io/<org>/paperrust          # the tag :latest stays
#   docker/nas/set-image.sh docker.io/<org>/paperrust
#
# The templates ship with the published image ghcr.io/paperrust/paperrust. Replaced are the image
# name (without tag) in docker-compose.yml, casaos/docker-compose.yml and unraid/paperrust.xml, and
# the project/icon URLs github.com/paperrust/paperrust if a second argument (new GitHub repository
# "<org>/<repo>") is given.
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
OLD_IMAGE="ghcr.io/paperrust/paperrust"
OLD_REPO="paperrust/paperrust"
new_image="${1:?Aufruf: set-image.sh <registry/org/name> [github-org/repo]}"
new_repo="${2:-}"
new_image="${new_image%:latest}"

files=("$HERE/docker-compose.yml" "$HERE/casaos/docker-compose.yml" "$HERE/unraid/paperrust.xml")
for f in "${files[@]}"; do
	sed -i "s#${OLD_IMAGE}:#${new_image}:#g" "$f"
	if [[ -n "$new_repo" ]]; then
		sed -i -e "s#github.com/${OLD_REPO}#github.com/${new_repo}#g" \
			-e "s#githubusercontent.com/${OLD_REPO}/#githubusercontent.com/${new_repo}/#g" "$f"
	fi
	echo "angepasst: ${f#"$HERE"/}"
done
grep -n "image:\|<Repository>" "${files[@]}"
