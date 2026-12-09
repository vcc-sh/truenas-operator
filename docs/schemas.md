# Schemas and editor support

Every build publishes the CRDs and a JSON schema per kind next to this site:

| File | Use |
|---|---|
| `crds.yaml` | The CustomResourceDefinitions, as the chart installs them, without Helm directives. |
| `schemas/<group>/<kind>_<version>.json` (`schemas/index.json` lists them) | One schema per kind, in the layout kubeconform and kubectl-validate expect. |
| `schemas/all.json` | One schema that matches any kind by `apiVersion` and `kind`, for editors that take a schema per file glob. |

All three live under `https://vcc-sh.github.io/truenas-operator/`. The schemas are the CRD
schemas with the manifest envelope added (`apiVersion`, `kind`, `metadata`) and objects closed,
so an editor flags a misspelt key the way the API server would. Field descriptions come from the
TrueNAS API document, so the same text appears in `kubectl explain`, in editor hovers and in the
[reference](reference.md).

## Editors

**VS Code, Neovim, Helix and others using the YAML language server.** Point the schema at the
files that hold your resources, by glob (VS Code `settings.json` shown; the YAML language
server's own `yaml.schemas` setting takes the same map):

```json
{
  "yaml.schemas": {
    "https://vcc-sh.github.io/truenas-operator/schemas/all.json": ["truenas/**/*.yaml"]
  }
}
```

or per file, as the first line:

```yaml
# yaml-language-server: $schema=https://vcc-sh.github.io/truenas-operator/schemas/storage.truenas.vcc.sh/dataset_v1alpha1.json
```

Completion, hover documentation and validation follow, including the `managementPolicies`
values, the enum values the API declares (`compression: ZSTD`, `lifetime_unit: WEEK`) and the
`…Ref` and `…SecretRef` fields.

**JetBrains (IntelliJ, GoLand, RustRover, PyCharm) with the Kubernetes plugin.** The plugin
reads CRD manifests directly: Settings → Build, Execution, Deployment → Kubernetes → Schemas →
**+** → URL → `https://vcc-sh.github.io/truenas-operator/crds.yaml`. A downloaded copy of that
file works too. Files whose `apiVersion` and `kind` match a CRD then get completion and
validation, with no per-file comment. Two things that do not work in that slot, although the
plugin shows a check mark for any URL it can fetch: the JSON schemas above (the list wants CRDs,
not schemas; the schemas go under JSON Schema Mappings with a file glob) and the chart's
`templates/crds.yaml`, which still carries Helm directives and does not parse.

## Validation in CI

```sh
kubeconform -strict \
  -schema-location default \
  -schema-location 'https://vcc-sh.github.io/truenas-operator/schemas/{{.Group}}/{{.ResourceKind}}_{{.ResourceAPIVersion}}.json' \
  truenas/
```

`kubectl explain` works once the CRDs are installed, for example
`kubectl explain dataset.spec.forProvider` or `kubectl explain smbshare.spec.forProvider.pathRef`.

## Generating locally

```sh
scripts/crd-schemas.py charts/truenas-operator/templates/crds.yaml site-out/
```
