# Architecture decision records

Each records one design decision: its problem, the options weighed and why one was chosen. An ADR on an open pull request is a proposal; merging it makes it the decision. A later decision that reverses or narrows one is a new ADR that supersedes or amends it. [Architecture](../src/architecture.md) describes the code as it is.

- [adr-reflectapi-001 — Decide what a type means in one place](adr-reflectapi-001-type-meaning-in-one-place.md): one built-in type table in `reflectapi` says what each type name means, then one shared representation every tool reads, gated on OpenAPI.
