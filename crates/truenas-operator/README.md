# truenas-operator

The operator binary and library: `crd` holds the shared custom-resource types and
`ProviderConfig`; `kinds.toml` is the hand-maintained description of the resource surface the
build turns into CRDs and controllers. `truenas-operator crds` prints the CRDs; `truenas-operator
run` reconciles them. See the repository's `docs/` for the resource model and `AGENTS.md` for
the rules.
