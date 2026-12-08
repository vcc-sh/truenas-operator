#!/bin/sh
# A release tag vX.Y.Z must name the version the workspace and the chart carry.
#   scripts/check-release.sh v0.2.0
set -eu
tag="${1:?usage: check-release.sh vX.Y.Z}"
case "$tag" in v[0-9]*) ;; *) echo "tag $tag is not vX.Y.Z"; exit 1 ;; esac
version="${tag#v}"
# A stale Cargo.lock fails the --locked release build; catch it here first.
cargo metadata --locked --format-version 1 >/dev/null || { echo "Cargo.lock is out of date: run cargo metadata and commit it"; exit 1; }
workspace=$(cargo metadata --no-deps --format-version 1 \
  | jq -r '.packages[] | select(.name == "truenas-operator") | .version')
chart=$(awk '$1 == "version:" {print $2}' charts/truenas-operator/Chart.yaml)
app=$(awk '$1 == "appVersion:" {gsub(/"/, "", $2); print $2}' charts/truenas-operator/Chart.yaml)
status=0
for pair in "workspace=$workspace" "chart version=$chart" "chart appVersion=$app"; do
  if [ "${pair#*=}" != "$version" ]; then
    echo "$tag names $version but ${pair%=*} is ${pair#*=}"; status=1
  fi
done
# Artifact Hub's changelog comes from CHANGELOG.md at package time; a release without a section
# would publish a chart with no changelog.
python3 scripts/chart-changes.py "$version" --check || status=1
exit $status
