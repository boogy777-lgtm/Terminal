# Terminal configuration (`tit/v1`)

`resolve_json(&str)` checks a complete document and returns owned snapshots sorted
by instance ID. It performs no IO, graph activation or runtime state changes.
The supplied [`default.json`](../../instances/default.json) runs one `main`
instance for SBER. [`examples.json`](../../instances/examples.json) resolves
three instances with different frame/EMA sets and Fibonacci participation.
Use [`instance.v1.json`](../../schemas/instance.v1.json) for the bundle and
[`template.v1.json`](../../schemas/template.v1.json) for standalone declarations.
JSON Schema checks the shape; the resolver additionally checks references,
applied parameter types, pins and cross-layer consistency.

## Layers and operations

The order is module defaults → oldest base template → selected template →
instance `config` → `overrides.config`. `extends` is one exact `id@X.Y.Z`
reference. Timeframes and parameter lists replace the entire list, retaining
declaration order. `regions` patches existing IDs, while `operations` uses
`add`, `remove` or `replace` by ID. There may be only one operation per ID in a
layer, and a patch cannot target the same ID as an operation in that layer.
Operations on distinct IDs are order-independent; references are checked against
the final composition. `replace` starts from the new definition's defaults.
`null` is not a deletion operator.

Supported definition contracts are `region.ema_stack@1.0.0`,
`region.fibonacci@1.0.0` and `region.context@1.0.0`. The current runtime
projection requires one enabled EMA region and accepts the frame keys supported
by `terminal-domain`. A Fibonacci region can be disabled or removed unless an
enabled region still requires it (a removal must also leave no dangling
references). Calendar, series and intraday anchor are configuration metadata;
the resolver does not claim source availability, session coverage or finality.

The context region exposes a `context` slot. It names an alias in the instance
`bindings`; each alias points to an exact pinned context reference.
`overrides.binding_operations` changes aliases by ID. `model_refs` likewise
requires exact pins. Context/model payloads belong to their providers, so this
resolver checks pin membership and carries those identities but does not load or
verify external payload bytes.

## Pins, revisions and provenance

The document lockfile records template and module definition hashes.
Templates in the selected inheritance chain and definition contracts used by
its layers are verified, not resolved to the newest installed version. To
migrate, add the new exact version, inspect the changes, and use an explicit
new pin and reference. A missing or mismatched local pin reports the calculated
hash but never writes or accepts it automatically. Standalone templates in
`templates/` are bundled inline by the supplied instance documents.

The hash format is `fnv1a128:` followed by 32 lowercase hex digits. It uses
FNV-1a-128 over compact UTF-8 JSON with sorted object keys after decoding to the
versioned Rust data model. It is a non-cryptographic identity check, not an
integrity guarantee against malicious content. The resolved snapshot carries
effective field provenance by JSON Pointer, a subset lockfile and a semantic
hash. `revision` and `ui_revision` are independent of that hash. Changing
effective periods, frames, bindings or model pins changes semantic identity;
reordering declaration collections does not.
