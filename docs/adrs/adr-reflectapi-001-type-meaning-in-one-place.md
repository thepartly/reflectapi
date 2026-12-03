---
id: adr-reflectapi-001
type: adr
author: hardbyte
last-reviewed: 2026-12-02
---

# adr-reflectapi-001 — Decide what a type means in one place

> **Each tool that reads a reflectapi schema learns what a type means from one shared layer, instead of restating it; each generator keeps only how its language writes that meaning.**

## Problem

The client generators, OpenAPI and `reflectapi diff` each need to know what a type means: that `uuid::Uuid` is a string that is never `null`, how wide a `u64` is, whether a key may be absent. Each restates these facts in its own name-keyed lists, so tools can disagree; diff already has.

<details>
<summary>Where the facts are restated, and the wrong answers so far</summary>

Distinct type names in each place, outside tests, on `main` at `1460780e`:

| Where | What it decides | Names |
|---|---|---|
| `wire::nullability` | which types read `null` (48 never do) | 61 |
| `wire::format` | a string's format, an integer's width | 17 |
| `codegen::python`, `typescript`, `openapi`, `rust` | each language's type, plus restated facts such as TypeScript's integer bounds | 56 (47 in its mapping table), 26, 26, 10 |
| `codegen::schema::symbol` | which names come from other crates | 17 |
| `diff` ([#256](https://github.com/thepartly/reflectapi/pull/256), open) | its own lists of strings, maps, integers, nullables | — |
| `Primitive.format` ([#241](https://github.com/thepartly/reflectapi/pull/241)) | the format again, as schema data | — |

- **Diff misjudged a newtype:** at `b6e777eb`, #256 reported `struct PetId(u32)` becoming `u32` as breaking. The generators' rule (`wire::shape::wrapped_field`) was out of its reach, in another crate. It was fixed in `8f5d4d7d` by copying the rule into diff.
- **Diff would misjudge `Bounded`,** for the same reason ([proposal](../proposals/schema-holds-data.md#where-the-length-rules-live)).
- On `main`, the restated copies agree today.

</details>

## Decision

**C — one shared table first, then one shared representation, gated on OpenAPI.**

- `reflectapi-schema` stays data, as [#266](https://github.com/thepartly/reflectapi/pull/266) proposes, and `Primitive.format` goes.
- One built-in type table in `reflectapi`, merging the tables each tool keeps today, says what each known type name means (kind, format, width). It reads names and adds nothing to the schema. Every tool reads it, with `wire`'s serde layout rules.
- Then a lowering builds an intermediate representation (IR): the schema with references resolved once. It keeps names, arguments and fallbacks, with facts attached only from the type table, and keeps request and response types apart, before any generator reshapes the schema.
- OpenAPI moves first, as the gate: it passes if OpenAPI does no reference resolution, generic substitution or newtype unwrapping of its own, and its code is simpler. If not, we stop at the type table and amend this ADR.
- The type table, lowering and IR compile only with `codegen` or `diff`; the runtime builder uses only `wire`'s request-header rules.
- A user's type takes a client's mapping, else its name's meaning, else its fallback (the simpler type it declares). [#129](https://github.com/thepartly/reflectapi/issues/129) keeps mappings in the generators.

Facts are written once; if the gate passes, tools also walk the schema the same way.

```mermaid
flowchart TB
  schema["reflectapi-schema: data"] --> lower["lowering: built-in type table and wire rules"]
  lower --> ir["IR: names kept, references resolved, per direction"]
  ir --> oa["OpenAPI (the gate)"] & diff["diff"] & gen["TypeScript, Python, Rust"]
```

Arrows point from what is read to its reader.

## Vision and bets

A new tool or kind of meaning, such as a length limit, is then added once and every tool picks it up.

<details>
<summary>What we know and bet</summary>

**We know**

- **Both of diff's misjudgments came from not reaching the shared rules:** the type table and helpers fix them without an IR.
- **Shared helpers have shipped five times:** #203, #204, #211, #263 and #265. `SemanticSchema`, the IR direction since #96, is read only by Python, for ordering, imports and naming ([Architecture](../src/architecture.md)).
- **Generators reshape before rendering:** two consolidation rules (`Schema::consolidate_types` and `TypeConsolidationStage`), `relax_deprecated_response_fields`, Python's `PhantomData` stripping, OpenAPI's inlined generics. Diff must judge the schema before these.
- **Only TypeScript maps a user's type to another type** (#262's overrides); Rust can reuse it through `shared_modules`; OpenAPI and Python can't yet.
- **Others give a type a name and a base type, with constraints as data:** the OpenAPI [format registry](https://spec.openapis.org/registry/format) with JSON Schema keywords, [Smithy](https://smithy.io/2.0/spec/constraint-traits.html), [TypeSpec](https://typespec.io/docs/language-basics/scalars/).

**We bet**

- **Helpers leave each tool to walk the schema itself** (resolve references, substitute generics, follow fallbacks, unwrap newtypes) and to remember to call them, which is where drift comes from next. Wrong if the gate fails. Then B is enough.

</details>

## Options

Judged on: how much tools share, and cost.

### A — Meaning stored as schema data (ruled out)

`Primitive.format` (#241): it restates what a built-in's name says, and #129 keeps type mappings in the generators.

### B — Shared type table and helpers, no IR

#266 carried through: tools call shared functions on the raw schema.

- ➕ Fixes the wrong answers so far, at the least cost, as shipped before.

### ✅ C — B, then an IR, gated on OpenAPI (chosen)

- ➕ Tools share how the schema is walked as well as what types mean.
- ➖ The most work, and #96's move to an IR has stalled once; the gate bounds it.

## Consequences

- Until every generator moves, tools read two sources; an IR change touches each.
- This answers #129's open question (helpers or an IR): an IR, if the gate passes.
- A user's type is mapped per client. OpenAPI and Python need TypeScript's mapping hook; codecs come later ([#242](https://github.com/thepartly/reflectapi/issues/242)).
- A follow-up ADR: const generic arguments as typed data (`{"const": 32}`), since the IR keeps type arguments, with a schema format bump before 0.27.0.

## Risks

### High impact: diff judges a reshaped schema

A breaking change ships as compatible. Mitigation: lowering before any reshaping, directions apart.

### Medium impact: the migration stalls halfway

Probability high, given #96. Mitigation: the gate; each step deletes what it replaces.

## Evidence to revisit

- Changes to the IR's shape come more often than the drift they prevent.
- Teams copy the same type mappings between clients: the server may then need a way to declare a type's meaning once.

## Delivery plan

Before it starts: #266 lands. It moves `wire` into `reflectapi`, moves the nullability, format and presence rules into a new `contract` module beside it, and removes `Primitive.format`, with generated clients unchanged.

1. One built-in type table says what each type name means; nullability, format and the generators' restated facts read it.
2. `reflectapi diff` ships from `reflectapi`, reading the type table and `wire`.
3. OpenAPI reads the IR (the gate).
4. Diff, Python, TypeScript and Rust read the IR; only the lowering reads the raw schema.

<details>
<summary>Work and checks per step</summary>

1. Turn `contract`'s nullability and format (and length, if `Bounded` has shipped) into type-table lookups, and add the string, map and integer facts diff needs. Replace restated facts such as TypeScript's decoder integer bounds. Check: no snapshot changes; a test that every name the type table knows is mapped by each generator, consistently with its kind.
2. Rebase #256 as `reflectapi::diff` behind a `diff` feature, with `contract` built for it. Replace its own lists with type-table calls. Check: #256's tests pass, plus a newtype becoming its field, and the proposal's `Bounded` cases.
3. Decide whether the IR extends `SemanticSchema`, adding a type map per direction since its single consolidated map can't keep them apart, or replaces it. Lower once; OpenAPI renders from it, with consolidation and inlining as its own passes. Check: snapshots and the conformance suite unchanged apart from listed fixes. Stop condition: the gate fails (Decision).
4. Move diff's resolver, then Python, TypeScript and Rust, deleting each one's raw-schema walks. Check: as in step 3.

</details>

<details>
<summary>Review record (for review agents, not for human reviewers)</summary>

- **Settled:** the IR was chosen without weighing a type table plus helpers — B is now an option with its pro, and C is gated on OpenAPI (Decision, Options).
- **Settled:** one IR conflicts with diff's per-direction needs and the generators' reshaping — the lowering runs before reshaping and keeps directions apart (Decision, Risks).
- **Settled:** the stall risk was rated too low — now high, with the gate as mitigation (Risks).
- **Settled:** meaning-as-schema-data was a false alternative to C — ruled out by #129's settled point that type mappings live in the generators (Decision, Options).
- **Settled:** the IR must not lose abstractions or define anything twice (maintainer review) — it keeps names, arguments and fallbacks, with facts only from the type table (Decision).
- **Settled:** "registry" read as new data beside the type name (maintainer review) — renamed the built-in type table: the existing per-tool tables merged, code that reads names, not schema data (Decision).
- **Settled:** the builder's runtime must not depend on codegen or diff layers (maintainer review) — the type table, lowering and IR build only with codegen or diff (Decision).
- **Settled:** the headline over-promised — generators keep their language mappings (preamble).

</details>
