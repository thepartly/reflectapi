---
id: adr-reflectapi-001
type: adr
author: hardbyte
last-reviewed: 2026-11-30
---

# adr-reflectapi-001 — Decide what a type means in one place

> **Each tool that reads a reflectapi schema learns what a type means from one shared layer, instead of restating it; each generator keeps only how its language writes that meaning.**

## Problem

The client generators, the OpenAPI generator and `reflectapi diff` each need to know what a type means: that `uuid::Uuid` is a string that is never `null`, how wide a `u64` is, whether a key may be absent. Each restates these facts in its own lists, keyed by type name, so a tool that misses or miscopies a rule reports the wrong thing about a schema. Diff has already done so.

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

- `reflectapi-schema` stays data: what the Rust types and serde attributes say, as [#266](https://github.com/thepartly/reflectapi/pull/266) proposes.
- One registry in `reflectapi` says what each type name means (kind, format, width), and every tool reads it, with `wire`'s rules for how serde lays a type out.
- Then a lowering builds an IR: the schema with each reference resolved once. It is built before any generator reshapes the schema, and keeps request and response types apart, so diff judges what serde writes. OpenAPI moves onto it first. If OpenAPI still reads the raw schema for most of its rendering, we stop at the registry and amend this ADR.
- `Primitive.format` stays until follow-up 1.

Facts are written once, and if the gate passes, every tool also walks the schema the same way.

```mermaid
flowchart TB
  schema["reflectapi-schema: data"] --> lower["lowering: registry and wire rules"]
  lower --> ir["IR: references resolved, per direction"]
  ir --> oa["OpenAPI (the gate)"] & diff["diff"] & gen["TypeScript, Python, Rust"]
```

Arrows point from what is read to its reader.

## Vision and bets

A new tool, or a new kind of meaning such as a length limit, is then added in one place, and every tool picks it up.

<details>
<summary>What we know and bet</summary>

**We know**

- **Both of diff's misjudgments came from not reaching the shared rules:** the registry and helpers fix them without an IR.
- **Shared helpers have shipped five times:** #203, #204, #211, #263 and #265. `SemanticSchema`, the IR direction since #96, is read only by Python, for ordering, imports and naming ([Architecture](../src/architecture.md)).
- **Generators reshape before rendering:** two consolidation rules (`Schema::consolidate_types` and `TypeConsolidationStage`), `relax_deprecated_response_fields`, Python's `PhantomData` stripping, OpenAPI's inlined generics. Diff must judge the schema before these.
- **Only TypeScript maps a user's type to another type** (#262's overrides); Rust can reuse it through `shared_modules`; OpenAPI and Python can't.
- **Others give a type a name and a base type, with constraints as data:** the OpenAPI [format registry](https://spec.openapis.org/registry/format) with JSON Schema keywords, [Smithy](https://smithy.io/2.0/spec/constraint-traits.html), [TypeSpec](https://typespec.io/docs/language-basics/scalars/).

**We bet**

- **Helpers leave each tool to walk the schema itself** (resolve references, substitute generics, follow fallbacks, unwrap newtypes) and to remember to call them, which is where drift comes from next. Wrong if, after the registry lands, OpenAPI's raw-schema reads are mostly rendering data: then B is enough.

</details>

## Options

Judged on: how much tools share, and cost.

### B — Shared registry and helpers, no IR

#266 carried through: tools call shared functions on the raw schema.

- ➕ Fixes the wrong answers so far, at the least cost, in the way that has shipped before.

### ✅ C — B, then an IR, gated on OpenAPI (chosen)

- ➕ Tools share how the schema is walked as well as what types mean.
- ➖ The most work, and #96's move to an IR has stalled once; the gate bounds it.

Where a user's own type's meaning is stored (schema data, as #241, or a mapping) is follow-up 1, not this decision; the registry takes either.

## Consequences

- Until the last generator moves, tools read two sources.
- Changing the IR's shape touches every tool that reads it.
- This answers [#129](https://github.com/thepartly/reflectapi/issues/129)'s open question: shared meaning reaches tools through an IR, if the gate passes.
- Two follow-up ADRs: (1) how a user's own type declares its meaning; (2) const generic arguments as typed data, decided before `Bounded` ships.

## Risks

### High impact: diff judges a reshaped schema

A breaking change could ship as compatible. Mitigation: the lowering runs before any reshaping and keeps directions apart.

### Medium impact: the migration stalls halfway

Probability high, given #96. Mitigation: the gate, and each step deletes what it replaces.

## Evidence to revisit

- Changes to the IR's shape come more often than the drift they prevent.

## Delivery plan

Before it starts: #266's `wire` and `contract` moves land on their own, with snapshots unchanged; its removal of `Primitive.format` and its `Bounded` wait for the follow-ups.

1. One registry says what each type name means; nullability, format and the generators' restated facts read it.
2. `reflectapi diff` ships from `reflectapi`, reading the registry and `wire`.
3. OpenAPI reads the IR (the gate).
4. Diff, Python, TypeScript and Rust read the IR; only the lowering reads the raw schema.

<details>
<summary>Work and checks per step</summary>

1. Turn `contract`'s nullability and format (and length, if `Bounded` has shipped) into registry lookups, and add the string, map and integer facts diff needs. Replace restated facts such as TypeScript's decoder integer bounds. Check: no snapshot changes; a test that every name the registry knows is mapped by each generator, consistently with its kind.
2. Rebase #256 as `reflectapi::diff` behind a `diff` feature, with `contract` built for it. Replace its own lists with registry calls. Check: #256's tests pass, plus a newtype becoming its field, and the proposal's `Bounded` cases.
3. Decide whether the IR extends or replaces `SemanticSchema`; its single consolidated type map can't keep directions apart. Lower once; OpenAPI renders from it, with consolidation and inlining as its own passes. Check: snapshots and the conformance suite unchanged apart from listed fixes. Stop condition: OpenAPI still reads the raw schema for most of its rendering.
4. Move diff's resolver, then Python, TypeScript and Rust, deleting each one's raw-schema walks. Check: as in step 3.

</details>

<details>
<summary>Review record (for review agents, not for human reviewers)</summary>

- **Settled:** the IR was chosen without weighing registry plus helpers — B is now an option with its pro, and C is gated on OpenAPI (Decision, Options).
- **Settled:** one IR conflicts with diff's per-direction needs and the generators' reshaping — the lowering runs before reshaping and keeps directions apart (Decision, Risks).
- **Settled:** the stall risk was rated too low — now high, with the gate as mitigation (Risks).
- **Settled:** meaning-as-schema-data was a false alternative to C — moved to follow-up 1 (Options).
- **Settled:** the headline over-promised — generators keep their language mappings (preamble).

</details>
