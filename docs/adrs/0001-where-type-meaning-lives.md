# ADR 0001: Where reflectapi decides what a type means

Status: proposed. It answers #129's open question, and responds to [the schema holds data, reflectapi holds meaning](../proposals/schema-holds-data.md) (#266).

## Context

reflectapi turns Rust types into a schema (`reflectapi-schema`, versioned JSON), and tools turn the schema into clients, OpenAPI, and soon a compatibility check (`reflectapi diff`, #256). Every tool needs to know what a type *means*: that `uuid::Uuid` is a string with format `uuid`, that a `u64` is an integer of 64 bits, that `Option<T>` accepts `null`, that a key may be absent, that `Bounded<String, 1, 32>` limits a length.

Today that meaning is decided in several places, each keyed by type name:

| Where | Decides |
|---|---|
| `impls/` (the `Input`/`Output` impls) | a primitive's description and fallback |
| `wire::format` | a string's format, an integer's width |
| `wire::nullability` (53 names) | which types never read `null` |
| `codegen::typescript`, `python`, `rust`, `openapi` (26, 48, 10, 26 names) | each language's type, plus facts such as "is a string" restated per backend |
| `diff` (#256) | its own lists: strings, maps, integer kinds, nullables |
| `Primitive.format` (#241) | the format again, as data |

The same fact ("a UUID is a string") is written in four or five of these. They drift: #256 reported a plain newtype as a breaking change because its own resolver didn't share the codegens' rules, and the proposal shows #256 misjudging `Bounded` for the same reason.

#129 set the direction in March: a compiler-style pipeline, with shared meaning made explicit once (`SemanticSchema`) and each backend rendering from it. Since then the shared layer has grown as helper functions (`wire`, `presence`, `layout`), moved into `reflectapi-schema` (#263) and, in #266, back into `reflectapi` as `wire` and `contract`. The direction has been right; the end state hasn't been written down, so each step has had to re-argue it.

## Decision drivers

1. **One source of truth** for each fact about a type, so codegen, OpenAPI and diff can't disagree.
2. **The schema stays faithful** to the Rust types and serde attributes, minimal and versioned, so old readers keep working (#257's format rule).
3. **Open world:** a user's own type, or another crate's (`ulid::Ulid`, `semver::Version`), can be described without changing reflectapi or configuring each client separately.
4. **Per-format wire forms:** a type may be written differently in JSON and MessagePack (`uuid::Uuid`: string versus 16 bytes).
5. **Backends stay thin:** they choose a language's types and syntax, not wire rules.

## How others do it

- **OpenAPI / JSON Schema:** a base JSON type plus an open-ended `format` name from a [registry](https://spec.openapis.org/registry/format) (`uuid`, `date-time`, `int64`), plus constraint keywords (`minLength`, `maxItems`). `format` is an annotation, not enforced, and generators use it to pick native types. Everything is data.
- **Smithy:** named shapes over a few simple types, and *traits* as data on shapes: [`@length`](https://smithy.io/spec/core.html), `@pattern`, `@range`. Wire details that differ by protocol, such as [`@timestampFormat`](https://smithy.io/2.0/spec/protocol-traits.html), default per protocol and can be overridden per member.
- **TypeSpec:** named scalars that extend a base (`scalar uuid extends string`) with decorators as data: [`@format`](https://typespec.io/docs/language-basics/scalars/), `@minLength`, `@pattern`. Emitters interpret them.
- **Protocol Buffers:** well-known types are known by name (`google.protobuf.Timestamp`), and the JSON mapping of each is defined per type, so the name carries a format-dependent wire form. Constraints come as options (data), in protovalidate.

The common shape: **a name gives identity and a base type; constraints and serialization variants are data attached to it; tools key their behaviour off a small set of base kinds, not off every name.**

reflectapi already has the name (`uuid::Uuid`) and the base (`fallback`, like TypeSpec's `extends`). What it lacks is one place that turns those into meaning, and typed data for constraint values.

## Options

### A. Meaning as data in the schema

`Primitive.format` (#241), plus constraint fields (lengths, ranges), written by the derive and the impls. Tools read fields, not names.

- Good: self-describing; outside tools need no reflectapi tables; open world for free.
- Bad: restates what the name says for built-ins, so tools need rules for both; a single `format` can't express a per-format wire form (driver 4); every new kind of meaning grows the schema format.

### B. Names only, tables in the tools (#266 as proposed)

The schema keeps names and serde data; `Primitive.format` goes; `reflectapi::wire` and `contract` hold tables keyed by name; diff moves into `reflectapi`. Const values stay as type arguments named `"32"`.

- Good: no restating; per-format forms are easy (`wire_form(name, mode)`); diff shares the tables once it moves.
- Bad: closed world: a type reflectapi doesn't know has no meaning beyond its fallback, and its author can only configure each client (TypeScript overrides today; OpenAPI and Python have no mapping hook); the tables stay parallel lists (nullability, format, length, each backend, diff), so drivers 1 and 5 aren't met; const values are values disguised as names.

### C. A compiler pipeline: one registry, one lowering, one IR (recommended)

```
reflectapi-schema        data: types, endpoints, serde facts; names, fallbacks,
  (versioned JSON)       typed const arguments; optional declared scalar info
        │
        ▼  lower (reflectapi::semantic, built with codegen | diff | builder)
  scalar registry        name → ScalarKind { String{format} | Int{bits,signed} | Float
                         | Bool | Bytes | Json | … } and its form per SerializationMode;
                         built-ins in one table, extended by what a type declares
  wire facts             shape, key presence, nullability, flatten layout, headers
  constraints            length bounds (later ranges, patterns)
        │
        ▼
  SemanticSchema (IR)    every reference resolved once: consolidated names, generics
                         substituted, fallbacks followed, distinct/transparent marked
        │
   ┌────┼──────────┬──────────┬───────────┐
   TS   Python     Rust       OpenAPI     diff       builder (headers only)
```

- **One registry** answers "what is `uuid::Uuid`": a string, format `uuid`; 16 bytes in MessagePack; never `null`. `nullability`'s list, `format`'s table, diff's lists and the facts each backend restates all derive from it. Backends keep only their language mapping (Python `UUID`, TypeScript a branded string), keyed by the registry's answer plus client overrides (#262).
- **The schema stays data** (agreeing with #266): no `format` field for built-ins, since the registry knows them. Two pieces of data are added because they are data, not meaning:
  - **typed const arguments**, `{"const": 32}`, instead of a reference named `"32"`, so a reader never guesses whether a name is a value;
  - **declared scalar info**, optional, for types the registry doesn't know: a user's primitive says "string, format `ulid`" once, in the schema, and every tool and client picks it up (TypeSpec's `scalar ulid extends string`). This is #266's "mapping the type declares, in `codegen_config`"; it replaces `Primitive.format` for the open-world case instead of removing it with nothing in its place.
- **Diff compares IRs.** A tightened `Bounded` limit, a `String` becoming a `uuid::Uuid`, a newtype becoming its field: diff sees what every client sees, because it reads the same lowering.
- **The builder** uses only the wire facts it needs (headers), so a server build doesn't compile the client rules (as #266 already does).

## Recommendation

Option C. It keeps #266's core insight (names carry meaning, the schema stays minimal, meaning lives in `reflectapi`) and adds what B lacks: one registry instead of parallel tables, an IR that diff and backends share, typed const values, and an open-world declaration for user types.

## Consequences and plan

1. **Land #266's moves** (`wire` and `contract` in `reflectapi`, diff to follow as `reflectapi::diff`). They are steps toward C.
2. **Hold the removal of `Primitive.format`** until declared scalar info replaces it, or keep `format` as that declaration (meaning "for a type the registry doesn't know") and stop the built-in impls writing it. Either way, a user type keeps a way to declare its format that reaches OpenAPI and Python, which have no mapping hook today.
3. **Typed const arguments** in schema format 2, with `Bounded` and `[T; N]` written that way. Readers of format 1 keep the named form. Do this before `Bounded` ships, so it's released once in its final form.
4. **Build the scalar registry** in `reflectapi::semantic`, and make `nullability`, `format`, `length` and diff read it. No generated output changes.
5. **Move backends onto the IR one at a time** (#129's staged plan): OpenAPI and diff first (they reason about meaning most), then Python, TypeScript, Rust.
6. **Per-format forms** come from the registry when a MessagePack client or OpenAPI's `application/msgpack` needs them.

## Open questions

- Is the open-world case pressing now? Do users have their own primitives with formats (IDs, money, ULIDs) that reach OpenAPI or Python clients?
- Does the IR replace `SemanticSchema`'s current role (ordering for Python), or extend it?
- Should declared scalar info be expressible in the derive (`#[reflectapi(scalar = "string", format = "ulid")]`), or only in hand-written impls?
