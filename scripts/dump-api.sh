#!/bin/sh
# Produce the middleware API dump from the published TrueNAS middleware container.
#
#   scripts/dump-api.sh [IMAGE] OUT
#
# Runs `middlewared --dump-api --keep-refs` inside IMAGE (default
# ghcr.io/truenas/middleware:master, which carries every API version the current middleware
# still serves) and writes the JSON to OUT. The image digest and the middlewared package version
# go to stderr so they can be recorded next to the vendored slice (see
# crates/truenas-api/specs/README.md). Then pick one version with scripts/slice-dump.py.
set -eu
case $# in
  1) image=ghcr.io/truenas/middleware:master; out=$1 ;;
  2) image=$1; out=$2 ;;
  *) echo "usage: dump-api.sh [IMAGE] OUT" >&2; exit 2 ;;
esac
echo "image:       $(docker image inspect "$image" --format '{{index .RepoDigests 0}}')" >&2
echo "middlewared: $(docker run --rm "$image" dpkg-query -W -f '${Version}' middlewared)" >&2
docker run --rm -e FAKE_ENV=1 "$image" python3 -m middlewared.main --dump-api --keep-refs > "$out"
echo "wrote $out ($(wc -c < "$out") bytes)" >&2
