# truenasctl

Command-line companion to `truenas-api`: call any method of a TrueNAS box, with the parameters
checked against the API document before anything is sent, and jobs waited on.

```sh
export TRUENAS_URL=https://nas.example.test TRUENAS_USER=svc-operator
export TRUENAS_API_KEY_FILE=~/.config/truenasctl/key
truenasctl info
truenasctl call pool.dataset.query '[[["name", "^", "tank/apps"]]]'
truenasctl call pool.dataset.create --roles
truenasctl jobs list --state RUNNING
```

The full guide, including exit codes and the `--roles` workflow for a scoped key, is in
[`docs/truenasctl.md`](../../docs/truenasctl.md).
