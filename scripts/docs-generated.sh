#!/bin/sh
# Produce the generated pages of the documentation site the way CI does, into docs/:
#   docs/reference.md       the CRD reference (crdoc, in a container; skipped with --no-crdoc or
#                           when docker is missing, leaving the committed stub in place)
#   docs/crds.yaml          the CRDs without Helm directives
#   docs/schemas/           one JSON schema per kind, all.json and index.json
# None of these are committed (see .gitignore; reference.md is a stub in git). Then:
#   mkdocs build --strict
set -eu
cd "$(dirname "$0")/.."
crds=charts/truenas-operator/templates/crds.yaml
if [ "${1:-}" != "--no-crdoc" ] && command -v docker >/dev/null 2>&1; then
  tmp=$(mktemp)
  sed -e '/^{{/d' "$crds" > "$tmp"
  docker run --rm -v "$tmp:/crds.yaml:ro" -v "$PWD/docs:/docs" \
    ghcr.io/fybrik/crdoc:0.6.2 --resources /crds.yaml --output /docs/reference.md
  rm -f "$tmp"
else
  echo "crdoc skipped; docs/reference.md stays the committed stub" >&2
fi
python3 -I scripts/crd-schemas.py "$crds" docs/
