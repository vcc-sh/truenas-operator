# CRD reference

This page is generated when the site is built: every field of every kind, with the description
the API document gives it, rendered by [crdoc](https://github.com/fybrik/crdoc) from the chart's
CRDs. It is not committed. To produce it locally run `scripts/docs-generated.sh` (needs Docker),
or install the CRDs and ask the cluster:

```sh
kubectl explain dataset.spec.forProvider
kubectl explain snapshottask.spec.forProvider.schedule
```

The same descriptions are in the [JSON schemas](schemas.md) for editor hovers.
