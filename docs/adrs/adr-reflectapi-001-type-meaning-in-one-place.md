---
id: adr-reflectapi-001
type: adr
author: hardbyte
last-reviewed: 2026-11-30
---

# adr-reflectapi-001 — Decide what a type means in one place

> **Every tool that reads a reflectapi schema (each client generator, OpenAPI and `reflectapi diff`) learns what a type means from one shared layer, instead of each keeping its own list.**

## Problem

Generators, OpenAPI and `reflectapi diff` each need to know what a type means: that `uuid::Uuid` is a string that is never `null`, or that a key may be absent. That knowledge is written separately in about six places, keyed by type name, and the copies drift, so tools disagree about the same schema.

<details>
<summary>Where the knowledge lives, and the drift it has caused</summary>

On `main` at `1460780e`:

| Where | Decides | Type names it lists |
|---|---|---|
| `wire::nullability` | types that never read `null` | 53 |
| `codegen::python`, `typescript`, `openapi`, `rust` | each language's type, plus facts each restates | 48, 26, 26, 10 |
| `wire::format` | a string's format, an integer's width | 17 |
| `diff` (#256) | its own lists of strings, maps, integers, nullables | — |
| `Primitive.format` (#241) | the format again, as schema data | — |

#256 reported a newtype becoming its field as breaking, because its resolver didn't share the generators' rules. The [schema-holds-data proposal](../proposals/schema-holds-data.md) shows #256 misjudging `Bounded` for the same reason.

</details>

## Decision

**C — one lowering into a shared representation.**

- `reflectapi-schema` stays data: what the Rust types and serde attributes say (as #266 proposes).
- A lowering in `reflectapi` builds one scalar registry (what each type name means), the wire facts and the constraints, and resolves every reference once, into an IR that grows out of today's `SemanticSchema`.
- The TypeScript, Python and Rust generators, OpenAPI and diff read the IR. Each generator keeps only its language's type mapping and its clients' overrides; the builder keeps the few wire facts it uses.
- `Primitive.format` stays until a follow-up ADR decides how a user's own type declares its meaning.

A fact about a type is then written once, not in six lists, so clients, OpenAPI and diff can't disagree.

```mermaid
flowchart TB
  schema["reflectapi-schema: data"] --> lower["reflectapi::semantic: registry, wire facts, constraints"]
  lower --> ir["IR"]
  ir --> ts["TypeScript"] & py["Python"] & rs["Rust"] & oa["OpenAPI"] & diff["diff"]
```

## Vision and bets

One place decides what every type means, so a new tool, or a new kind of meaning such as a length limit, is added once and every client agrees.

<details>
<summary>What we know and bet</summary>

**We know**

- **Six parallel lists:** counted above, at `1460780e`.
- **Drift has caused wrong answers:** #256's newtype and `Bounded` misjudgments, above.
- **One `format` field can't express every wire form:** `uuid::Uuid` is a string in JSON and 16 bytes in MessagePack, because its `Serialize` checks `is_human_readable()` (proposal, change 4).
- **Only TypeScript can map a user's type:** #262's overrides. OpenAPI's and Python's configs have no mapping hook.
- **Only Python reads `SemanticSchema`,** and only for ordering ([Architecture](../src/architecture.md)).
- **Others separate identity from detail:** OpenAPI's [format registry](https://spec.openapis.org/registry/format), Smithy's [traits](https://smithy.io/spec/core.html) and TypeSpec's [scalars](https://typespec.io/docs/language-basics/scalars/) give a type a name and a base type, with constraints and wire details as data attached to it.

**We bet**

- **One IR serves every backend:** wrong if, once moved, a backend still reads the raw schema for most of its rendering.
- **Backends move one at a time without changing output:** the snapshots and the conformance suite catch a regression. Wrong if a move needs output changes beyond bug fixes.

</details>

## Options

Judged on: one source of truth, describing a user's own type, keeping the schema minimal, cost.

### A — Meaning as data in the schema

`Primitive.format` (#241), plus fields for constraints. Tools read fields, not names.

- ➕ A user's own type describes itself, and every tool reads it.
- ➖ Restates what a built-in's name says, so tools need rules for both, and one `format` can't express a form that differs by serialization format.

### B — Names only, tables in the tools

#266 as proposed: `Primitive.format` removed; `reflectapi::wire` and `contract` keep tables keyed by name.

Wins if drift stays rare: it is the smallest step, and C builds on it.

### ✅ C — One lowering into a shared representation (chosen)

B's direction carried through: the tables become one registry, and every tool reads the IR it builds.

- ➕ Each fact is written once; diff judges a change as the generators render it.
- ➖ The most work: each backend is moved onto the IR in turn, and the IR becomes an internal API they all depend on.

## Consequences

- Until the migration ends, some backends read the IR and some the raw schema.
- Changing the IR's shape touches every backend.
- #266's module moves land as they are; its removal of `Primitive.format` waits for follow-up 1.
- Two follow-up ADRs: (1) how a user's own type declares its meaning; (2) const arguments as typed data, `{"const": 32}` rather than a reference named `"32"`, ideally before `Bounded` ships.

## Risks

- **The migration stalls halfway** (medium probability, medium impact): two paths to maintain. Mitigation: each phase deletes what it replaces.
- **The IR is shaped for the first backends** (medium, low): later ones work around it. Mitigation: OpenAPI and diff go first; they need the most meaning.

## Evidence to revisit

- A backend moved onto the IR still reads the raw schema for most rendering.
- No user declares their own primitive types: follow-up 1 is then moot.
- A MessagePack client lands: forms per serialization format move into the registry.

## Delivery plan

1. `wire` and `contract` live in `reflectapi` (#266's moves).
2. Diff lives in `reflectapi` and reads them; its own lists are gone.
3. One scalar registry; nullability, format, length and diff read it, and their lists are gone.
4. OpenAPI and diff read the IR, then Python, TypeScript and Rust, each dropping its raw-schema reads.

## Open questions

- Does the IR extend `SemanticSchema` or replace it?
- Do users have their own primitives with formats that reach OpenAPI or Python clients?
