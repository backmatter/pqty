# `pqty.env/v1`

`pqty.env/v1` is the renderer-neutral projection of an exact package
environment:

```sh
pqty env --lock pqty.lock
```

The lock contains source declarations and resolution explanations. The
environment contains only what a renderer needs to identify and mount the
package layer.

## Fields

| Field | Meaning |
| --- | --- |
| `schema` | `pqty.env/v1`, or `pqty.env/v2` for a `pqty.lock/v2` lock. |
| `fingerprint` | Opaque SHA-256 identity of the complete manifest. |
| `lock_schema` | Schema of the producing lock. |
| `registries` | Pinned package origins and metadata digests. |
| `requirements.engines` | Known engine constraints; empty means unspecified. |
| `requirements.external_tools` | Explicit non-engine runtime requirements. |
| `font_maps` | Registry-declared map fragments required by the closure. |
| `languages` | Available language declarations with exact loader/pattern/exception paths, projected from locked provider metadata and files. Omitted when empty. |
| `packages` | Provider, source, integrity, and dependency metadata. |
| `files` | Exact package-owned runtime-file index. |

Every `files[].tds_path` is relative to a TEXMF root, for example
`tex/latex/graphics/graphicx.sty`. It cannot begin with `texmf-dist/`, `/`, or
`..`. `request_name` is the basename normally requested by TeX, and `owner`
identifies its provider.

The fingerprint is deterministic for this schema, but consumers should treat
it as opaque.

## Integration rules

- Include `fingerprint` in compilation cache keys.
- Mount the materialized TEXMF root through the renderer's normal input-root
  mechanism.
- Combine the manifest with the renderer's engine, format, configuration,
  font, and sandbox identity.
- Do not depend on the order of `packages` or `files`.

A complete generated example is
[`tests/golden/v1/environment.json`](../tests/golden/v1/environment.json).
The machine-readable schema is
[`schemas/pqty.env.schema.json`](../schemas/pqty.env.schema.json).

The environment of a [`pqty.lock/v2`](lockfile-schema.md#pqtylockv2) lock is
`pqty.env/v2`. It has the same fields. `registries` ends with one of kind
`pqty`, and packages from it list their `artifacts`. Its schema is
[`schemas/pqty.env.v2.schema.json`](../schemas/pqty.env.v2.schema.json).

Provider entries in `pqty.lock/v1` retain registry `AddHyphen` declarations in
`hyphenation` (omitted when empty). The environment exposes only declarations
whose complete loader and data files are already present in the exact closure;
it never expands that closure to enable a language. Ambiguous file ownership or
language names fail rather than select an arbitrary definition. Language metadata
participates in the environment fingerprint. Frozen offline replay therefore
needs no registry metadata fetch to generate language configuration.
