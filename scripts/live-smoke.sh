#!/usr/bin/env bash
# Smoke-test truenasctl against a real box: the handshake, a read, the job table, and one
# dataset created and removed under <pool>/k8s-test. Nothing outside that dataset is touched.
# The operator's own live suite (`cargo test -p truenas-operator --test live`) reads the same
# variables and exercises every implemented kind; run it after this passes.
#
# Set in the shell before running (the script never reads a key from a flag):
#   TRUENAS_URL           https://nas.example.test
#   TRUENAS_USER          the user the API key belongs to
#   TRUENAS_API_KEY_FILE  path to the key (or TRUENAS_API_KEY in the environment)
#   TRUENAS_SMOKE_POOL    the pool to create the test dataset in
#   TRUENAS_INSECURE=1    optional, for a factory self-signed certificate
set -euo pipefail

: "${TRUENAS_URL:?set TRUENAS_URL}"
: "${TRUENAS_USER:?set TRUENAS_USER}"
if [[ -z "${TRUENAS_API_KEY_FILE:-}" && -z "${TRUENAS_API_KEY:-}" ]]; then
  echo "set TRUENAS_API_KEY_FILE or TRUENAS_API_KEY" >&2
  exit 1
fi
: "${TRUENAS_SMOKE_POOL:?set TRUENAS_SMOKE_POOL (the test dataset goes under <pool>/k8s-test)}"
case "$TRUENAS_SMOKE_POOL" in
  */*) echo "TRUENAS_SMOKE_POOL must be a pool name, not a dataset path" >&2; exit 1 ;;
esac

dataset="${TRUENAS_SMOKE_POOL}/k8s-test/tnop-smoke"
ctl=(${TRUENASCTL:-cargo run -q -p truenasctl --})

step() {
  local name=$1; shift
  if "$@" >/dev/null; then
    echo "ok   $name"
  else
    echo "FAIL $name" >&2
    exit 1
  fi
}

step "info" "${ctl[@]}" info
step "call system.version" "${ctl[@]}" call system.version
step "call core.get_jobs" "${ctl[@]}" call core.get_jobs '[[["state", "=", "RUNNING"]]]'
step "create $dataset" "${ctl[@]}" call pool.dataset.create \
  "[{\"name\": \"$dataset\", \"type\": \"FILESYSTEM\", \"create_ancestors\": true}]" --wait
step "delete $dataset" "${ctl[@]}" call pool.dataset.delete "[\"$dataset\"]" --wait
echo "all ok against $("${ctl[@]}" call system.version)"
