# Changelog

## Unreleased

### Fixed

- **Routes of a builder nested twice are served.** Nesting a builder that had itself nested another dropped the innermost routes: they were in the schema, so clients called them, but the server answered 404. Chained `extend` dropped them the same way. If you worked around this by also nesting the inner builder directly, remove that, or its routes are registered twice. ([#277](https://github.com/thepartly/reflectapi/pull/277))

## 0.27.0

Promotes 0.27.0-alpha.0 to stable, with the changes below on top. Upgrading from 0.26, read the 0.27.0-alpha.0 notes too: they are part of this release.

### Added

- **`reflectapi::Bounded<T, MIN, MAX>`**, and `BoundedMax<T, MAX>` for an upper bound only: a string or collection whose length is within `MIN..=MAX`. A request with another length fails to deserialize, so it's rejected with HTTP 400 before the handler runs. Strings count characters, collections count entries. Every generated client checks the bounds before sending. See [Lengths](https://reflectapi.rs/concepts/types.html#lengths).
  - **TypeScript:** a type of its own, made with `bounded(value, MIN, MAX)`, which throws a `BoundsError`, or `bounded.try`, which returns a `Result`. A plain value or other bounds don't compile.
  - **Python:** Pydantic `min_length`/`max_length` on the field.
  - **Rust client:** `reflectapi::Bounded` itself.
  - **OpenAPI:** `minLength`/`maxLength`, `minItems`/`maxItems` or `minProperties`/`maxProperties`.
- **Fixed-size arrays are checked in every client**: `[T; N]` gets `Field(min_length=N, max_length=N)` in Python and `minItems`/`maxItems` in OpenAPI, and the TypeScript client has `fixedSizeArray(items, N)` (and `fixedSizeArray.try`) to check an array built at runtime, instead of an unchecked cast.
- **More in `reflectapi-conventions`:**
  - **`rate_limited`:** `RateLimited { retry_after_seconds }`, the `rate_limited` case of a call's error. Its `ResponseError` answers `429` with a `retry-after` header of the same number, so a case of an error enum marked `#[reflectapi(transparent)]` gives the response both: `{"kind": "rate_limited", "retry_after_seconds": 30}`. See [Rate limiting](https://reflectapi.rs/design/conventions.html#rate-limiting).
  - **`units`:** `Unit`, the guidelines' table of units as an enum, open in responses, written as each unit's name (`millimeter`) and read from its name or its symbol (`mm`). `Unit::name()`, `symbol()` and `suffix()` give its three spellings (`"millimeter"`, `"mm"`, `Some("_mm")`); clients get the names alone. `Quantity { value, unit }` is a value with its unit, for a quantity whose unit varies with the value. See [Units](https://reflectapi.rs/design/conventions.html#units).
  - **More lints:** `unit_suffixes` reports a field whose name spells a unit another way than the table, such as `_secs`, `_millis` or `_kb`, or counts `_cents`; `output_enums_open` reports an enum reachable from a call's output, its stream's items or its error type that isn't `#[reflectapi(open)]`.

### Changed

- **Breaking: a const generic's value is a type argument of its own, and the schema format is 2.** `[u8; 3]` was `std::array::Array` with the arguments `u8` and a reference to a type named `"3"`, so every reader had to parse a name to tell a value from a type, and walks over the types, renames included, took `"3"` for one. `TypeReference::arguments` is now `Vec<TypeArgument>`, each a `Type(TypeReference)` or a `Const(i128)`, written in JSON as `{"const": 3}`:
  - **Definitions:** a const parameter says the type of its value, as `TypeParameter::const_type`, written `{"name": "N", "const": {"name": "usize"}}`. `[T; N]`'s `N` and `Bounded`'s `MIN` and `MAX` are `usize`.
  - **`build()` refuses a reference whose arguments don't fit the parameters of the type it names:** a type where a parameter takes a value, a value where it takes a type, or a different number of them. A lifetime parameter, such as `'a`, takes none.
  - **Schema JSON:** format 2, since a format 1 reader can't read `{"const": 3}`; it refuses the schema and says to upgrade. A format 1 schema still reads, its numeric argument names as values.
  - **Migrating:** pass a reference as an argument with `.into()`, as in `TypeReference::new(name, vec![inner.into()])`, and write a value as `TypeArgument::Const(n)`. To walk the types an argument holds, use `TypeReference::type_arguments()`, or `type_argument(i)` for one.
  - **Generated clients and OpenAPI are unchanged.**
- **Breaking: `Primitive::format` is removed**, with `Primitive::with_format`. A primitive's format always followed from its name, `uuid::Uuid` is a UUID, and the generators already read it from a table of names for a schema without it; that table is now the only source. This alone needs no new schema format: a 0.26 schema's `format` keys are ignored, and a 0.26 reader derives the format from the name, as it did for a schema without them. A primitive of your own no longer declares a format in the schema: map it in the tool instead, such as a TypeScript type override.

### Fixed

- **TypeScript: a distinct type over another distinct type is its own type.** Every brand shared one key, so `OrderId` and `ShopId`, both over a distinct `ProductId`, were assignable to each other, and `__Wire` of either was `unknown`, so a type override reaching it was checked against nothing. Each brand is now a key named for its type, holding the plain value's type: brands nest, and `__Wire` finds the wire type at any depth. `Bounded` uses the same brand, named for its bounds.

## 0.27.0-alpha.0

### Added

- **A TypeScript client can choose its own type for a schema type**, such as a UUID type from a package it already uses: `typescript::Config::type_override("uuid::Uuid", r#"import("@acme/ids").Uuid"#)`, or `--typescript-type 'uuid::Uuid=import("@acme/ids").Uuid'` on the CLI. Every reference to the type uses it. `generated.ts` checks that each override is assignable to the type it replaces, as that type is on the wire, so `tsc` refuses one a request would send as something else, such as a `Date` for a timestamp string. Responses aren't converted: a response's value is the JSON value, typed as the override. Overriding a type the schema doesn't have, or one with type parameters, is an error. See [TypeScript types chosen by the client](https://reflectapi.rs/concepts/types.html#typescript-types-chosen-by-the-client). ([#240](https://github.com/thepartly/reflectapi/issues/240))
- **The schema JSON records its format version**, as `"format_version": 1`, its first key. A reader accepts any format up to its own and refuses a newer one with an error that says to upgrade `reflectapi-cli`, where it used to ignore what it didn't know and generate a client that was silently wrong. A schema written before this release has no version and reads as format 1. Within a format, changes are additive: anything an older reader would get wrong by ignoring it, such as a new route kind, needs a new format. `Schema` gains the public field `format_version`, and the crate exports `SCHEMA_FORMAT_VERSION` and `SchemaFormat`, which reads and checks only the version, wherever its key is in the JSON. ([#246](https://github.com/thepartly/reflectapi/issues/246))
- **`reflectapi::Raw<T>`** (feature `json`): a `T` kept as the JSON it arrived as, so the server can store or forward it unchanged, read a few fields with `peek` or decode it with `decode`. The schema and clients see a `T`. With MessagePack the value is converted to and from JSON text, keeping key order and every field.
- **`reflectapi::Encoded<T>`** (feature `json`): a typed value encoded into a string, for clients to pass back without reading, such as a page cursor: a typed `T` on the server, a string (JSON, then base64url) on the wire. Encoded, not secret. See [Encoded values](https://reflectapi.rs/concepts/types.html#encoded-values).
- **`reflectapi-conventions`**, a new crate: types for one opinionated style of API, shared by the services that use them, and lints against the API design standard:
  - **`pagination`:** `PageRequest` (`cursor`, `limit`), `NonPaginatedList` and `ForwardPaginatedList`, each keeping its items under `items`. The cursor is a `String` by default; `PageRequest<Encoded<Cursor>>` decodes it on arrival while clients still see a string.
  - **`identity`:** `Identity<I>` and `IdentityData<I, D>`, the data's fields flattened beside the identity, for entities identified in more than one way and for bulk-write items.
  - **`lints`:** checks of a schema against the rules of [Partly's HTTP API Guidelines](https://reflectapi.rs/design/guidelines.html) that its shape can show, one function per rule for `Builder::validate`, or all of them through `lints::ALL`: call names (form, `kebab-case`, two levels of resources, a version as a suffix, no `create`, `delete` and the like, no `search-by-…`), requests, responses and errors as objects, enums with fields and error types written in `kind`, `snake_case` field names and enum values, header names, and type names (a type named as a call's request, response or error names that call, no `Enum` or `Struct` suffix, no `Error` suffix on an error's cases, two modules at most, no `models` or `errors` module), and this crate's own types renamed to `reflectapi::`. See [Lints](https://reflectapi.rs/design/conventions.html#lints).
  - **`conflict`:** an `if` clause on a write, `{"if": {"exists": "replace"}, …}`. A write is a `Conditional` of its data and a clause, with aliases such as `InsertOrElse`, `UpdateOrElse` and `RemoveOrElse`. A route takes its actions as one set from the `conflict::actions` catalogue, such as `ReplaceOrAbort` or `AbortOrIgnore`: every combination of `abort`, `ignore`, `replace` and `update` (with or without fields). A set doesn't name its side: `exists` or `not_exists`, the clause field it fills, does. A set with `abort` defaults to it; one without has no default, so the client chooses, and its route takes a `…OrElseRequired` alias, such as `InsertOrElseRequired`, whose `if` and action are required. `Idempotent` marks the sets without `abort`, for writes the server may process more than once. `conflict::matching`'s clauses add a condition on the entity's existence or edition.

  An API renames them from the crate's path to `reflectapi::`, `.rename_types("reflectapi_conventions::", "reflectapi::")`, so they have the same names in every API that uses them, such as `reflectapi.pagination.PageRequest`; the lint `conventions_types_renamed` checks it. Every generated client has its own copy of the types, a Rust client too, so a client's crate doesn't depend on `reflectapi-conventions`.
- **The schema leaves out type parameters it doesn't use**, with their arguments wherever the type is used, and the types only they reached. A parameter that reflection erases, such as `C` in a field `Option<Encoded<C>>`, which is a `string` on the wire, no longer gives clients a type parameter, and the type it held, that they never read.
- **`ValidationError` can name the rule it enforces**, in its new field `rule`, set with `with_rule`, so an app can relax a validator for one rule by filtering on it.
- **`reflectapi::Empty` is `Copy` and `Hash`**, so an enum holding it can derive both.

### Changed

- **Breaking: a route's error implements `ResponseError`, and its derive is `#[derive(reflectapi::ResponseError)]`.** `ResponseError` gives the response's `status()` and the `headers()` it adds, none by default, and has `Output` and `Serialize` as supertraits, so a handler's error is bound by `ResponseError` alone. To migrate:
  - `#[derive(reflectapi::StatusCode)]` becomes `#[derive(reflectapi::ResponseError)]`, with the same attributes and checks.
  - An `impl StatusCode` with `response_headers` becomes an `impl ResponseError` with `status` and `headers`.
  - A boxed error, `Box<E>`, is a route's error only when `E` implements the deprecated `StatusCode`. An app boxing a derived error implements `ResponseError` for `Box<ItsError>` itself until `StatusCode` is removed; `Arc<E>` forwards `ResponseError` when `Arc<E>` is `Serialize` (serde's `rc` feature).
- **Breaking: the public schema and codegen structs are `#[non_exhaustive]`, so adding a field to one is no longer a breaking change.** Most recent releases broke only because a struct such as `Primitive` gained a field. Build these types with their constructors and set the public fields you need, instead of a struct literal or `..Default::default()`. For example, `let mut field = Field::new(name, type_ref); field.required = true;`, or `let mut config = python::Config::default(); config.format = false;`.
  - **`reflectapi-schema`:** `Schema`, `Function`, `TypeReference`, `TypeParameter`, `Primitive`, `Struct`, `Field`, `Enum`, `Variant`, `Deprecation` and the codegen configs, and the error `InvalidDeprecationDate`.
  - **`reflectapi`:** `codegen::python::Config`, every OpenAPI spec type (`openapi::Spec`, `Tag` and the rest), `BuildError`, `ValidationError` and `ValidationPointer`.
  - **Still exhaustive:** the enums that describe the wire (`Type`, `Fields`, `Representation`, `OutputType`, `SerializationMode`). A new variant of one changes what a client sends or accepts, so code that matches on it should have to handle it.
  - **Patterns and matches:** a pattern destructuring one of these structs needs a trailing `..`, and a `match` on `BuildError`, `ValidationPointer`, `InvalidDeprecationDate` or an OpenAPI enum such as `openapi::Type` needs a wildcard arm. `openapi::InlineOrRef` stays exhaustive: it's the two-way choice between an inline schema and a `$ref`.
  - **Generated code:** the derive now builds schema types with constructors, so it keeps compiling when a field is added.
  - **Removed:** the unused `reflectapi::codegen::Config`.

  ([#247](https://github.com/thepartly/reflectapi/issues/247))
- **The user guide is at [reflectapi.rs](https://reflectapi.rs/).** The derives' compile errors, generated clients' headers, the crates' homepages and docs.rs link there. Links to thepartly.github.io/reflectapi redirect to the same page.

### Deprecated

- **`StatusCode`**: implement `ResponseError` instead, renaming `status_code` to `status`. An `impl StatusCode` without `response_headers` still compiles, with a warning, and implements `ResponseError` with no headers. It goes in the next breaking release, and `Box<E>` then forwards `ResponseError`.

### Fixed

- **A route on wasm32 can await a call through a generated client.** In 0.26.0 the client runtime stopped requiring `Send` on wasm32, but the builder still required a route's handler and a stream route's stream to be `Send`, so a wasm32 server whose route called another API didn't build. Both are now bound by `MaybeSend`, which moves from `rt` to the crate root, `reflectapi::MaybeSend`, and stays at `reflectapi::rt::MaybeSend` too. On wasm32, `dispatch::ReplyStream` isn't `Send` either. Native bounds are unchanged.
- **A schema with a `NonZeroU8` to `NonZeroU128` and no plain integer of its width no longer crashes OpenAPI generation.** The non-zero types name the plain integer as their fallback, and now add it to the schema.
- **Two different types under one name are a build error, where clients silently kept one.** If `rename_types` or `glob_rename_types` mapped two different types onto one name, `build()` succeeded, and every generated client kept only one of them. Which one depended on route order, so routes using the other got the wrong shape. The same happened when `nest` or `extend` merged builders with different types of the same name. `build()` now merges copies of one definition and fails on different types, naming the type and whether it's a request or response type. `Typespace` gains `dedup_types` and `conflicting_types`. ([#181](https://github.com/thepartly/reflectapi/issues/181))
- **`build()` refuses schemas whose clients would lose data or fail to compile**, always:
  - **Two untagged unit variants in one enum.** Both are written as `null`, and `null` reads back as the first.
  - **An untagged unit variant inside `Option` or `reflectapi::Option`.** `Some` of it is written as `null`, which reads back as `None`.
  - **A reference through a shadowed module name**, such as a type in `a::b` referring to `a::b::a::Leaf`. TypeScript and Python look names up from the innermost scope outward, so inside `a::b` they read `a::…` as `a::b::a::…`, and the generated client doesn't compile or import. A module named like a top-level one is still fine when nothing in its scope crosses it.
- **TypeScript and Rust codegen fill a built-in type's parameters in one pass**, so a parameter's name is no longer found inside an argument already filled in, such as `N` inside a type named `Node` in `FixedSizeArray<T, N>`.

## 0.26.0

The user guide moves to [thepartly.github.io/reflectapi](https://thepartly.github.io/reflectapi/), with new pages on [how reflectapi works](https://thepartly.github.io/reflectapi/concepts/how-it-works.html), [what goes over the wire](https://thepartly.github.io/reflectapi/concepts/wire.html), errors, types, organising, evolving and testing an API. docs.rs now documents every feature. Python clients are stable.

### Added

- **`cargo binstall reflectapi-cli`** downloads a prebuilt `reflectapi` instead of building it. Each GitHub Release carries one for Linux (x86_64 and arm64, static), macOS (Apple silicon and Intel) and Windows (x86_64).
- **`#[reflectapi(distinct)]`** keeps a newtype, such as `struct UserId(Uuid)`, a type of its own in generated clients, as Rust does, so one ID can't be passed where another of the same wire type is expected. The wire is unchanged.
  - **TypeScript:** a branded type with a constructor of the same name.
  - **Rust client:** a newtype rather than a type alias.
  - **OpenAPI:** a named component.
  - **Python:** a `NewType`, such as `NewType("UserId", UUID)`, for a non-generic distinct type around a string, number, UUID, date, path or IP address; any other distinct type is the type it wraps, as before.

  See [Distinct types](https://github.com/thepartly/reflectapi/blob/main/docs/src/getting-started/attributes.md#distinct-types). ([#240](https://github.com/thepartly/reflectapi/issues/240))

- **A schema primitive says what its string is**: `Primitive::format`, a JSON Schema or OpenAPI format such as `uuid`, `date-time`, `date-time-local`, `date`, `time-local` or `uri`, or a type's own, such as `decimal`. reflectapi's `uuid`, `chrono`, `url` and `rust_decimal` types set it, and your own primitive can, with `Primitive::with_format`. Generators read it in one place, falling back to the built-in types' formats for a schema written before it existed. ([#240](https://github.com/thepartly/reflectapi/issues/240))
- **docs.rs documents every feature**: `Builder`, the `axum` and `dispatch` modules, `StatusCode`, and now `reflectapi::rt`, the runtime of generated Rust clients, and `reflectapi::codegen`, each labelled with the feature it needs. Before, docs.rs built the default features only.
- **The derives' compile errors link to the guide**: an `Input` or `Output` error ends with `help: see` the attributes reference, a `StatusCode` error with [A route's error](https://thepartly.github.io/reflectapi/getting-started/attributes.html#a-routes-error).
- **Generated clients name the guide** in their header comment, a `Guide:` line under "This file was generated by reflectapi-cli".

### Changed

- **Every package is licensed `MIT OR Apache-2.0`**, at your option, as most Rust crates are. The crates were `Apache-2.0` and `reflectapi-runtime` was `MIT`; both now ship `LICENSE-APACHE` and `LICENSE-MIT`.
- **The Python client puts a route where the Rust and TypeScript clients do**: at its name's `.`-separated path, to any depth. `pets.list_all` is `client.pets.list_all`, `admin.users.get` is `client.admin.users.get` and `offer_rules.get` is `client.offer_rules.get`, where Python split a name at its first `_`, or else its first `.`, making them `client.pets_list.all`, `client.admin.users_get` and `client.offer.rules_get`. This breaks nobody yet: each old name remains as a deprecated alias of the same method, which warns with a `DeprecationWarning` naming the new path and is `@deprecated` for type checkers. The aliases will be removed at 1.0. An old name that is also a new one, such as `client.admin.users_get` when there's a route `admin.users_get`, calls the new one's route. A route whose name is also a group's, such as `admin.users` beside `admin.users.get`, is called as the group: `client.admin.users()`. A group's class now takes the `Client` or `AsyncClient` it belongs to rather than a `ClientBase`, and is numbered if a model has its name. ([#249](https://github.com/thepartly/reflectapi/issues/249))
- **OpenAPI gives every sized integer its format and range**: `u8` is `{"type": "integer", "format": "uint8", "minimum": 0, "maximum": 255}`, `i64` is `int64` and `u64` is `uint64` with `minimum: 0`, using the OpenAPI format registry's names. Every integer was a plain `integer`, so a client generator couldn't tell a `u64` from a `u8` (to choose a `bigint`, say), and a validator didn't know an unsigned value can't be negative. `i128` and `u128`, which have no registered format, are unchanged, and `isize`/`usize`, as wide as the server's pointers (32 bits on wasm32), get no format; `usize` gets `minimum: 0`. ([#242](https://github.com/thepartly/reflectapi/issues/242))
- **The client runtime doesn't require `Send` on wasm32**, so a generated Rust client builds for the browser or a Worker, with `reqwest` or a transport over `fetch`. `rt::Response::body` is an `rt::BoxStream`, which is `Send` everywhere but wasm32, and a generated stream method requires `C::Error: rt::MaybeSend` rather than `Send`. Native types are unchanged. ([#237](https://github.com/thepartly/reflectapi/issues/237))
- **TypeScript names the type of a string with a format**: a `uuid::Uuid` is `uuid.Uuid`, a `chrono::DateTime` `chrono.DateTime` and a `url::Url` `url.Url`, each an exported alias of `string` documented with its format, where all were `string`. The types are the same, so no code changes. ([#240](https://github.com/thepartly/reflectapi/issues/240))
- **OpenAPI gives `url::Url`, `chrono::NaiveTime`, `rust_decimal::Decimal` and your own formatted primitives their `format`** (`uri`, `time-local`, `decimal`), as it did for UUIDs and dates; they were plain strings. `chrono::NaiveDateTime` is `date-time-local` rather than `date-time`, which requires a UTC offset that serde doesn't write for it. ([#240](https://github.com/thepartly/reflectapi/issues/240))
- **Python clients are stable**, as TypeScript and Rust are, and the `reflectapi-runtime` package is classified `Production/Stable`.


### Fixed

- **A generated Rust client's tuple structs have public fields**, so one can be built outside the generated module: `pub struct Pair(pub u8, pub String)`. They were private, so `Pair(1, "one".into())` didn't compile.
- **Type checkers see the types of fields from other namespaces in multi-file Python clients.** A field such as `kind: myapi.model.Kind` in `myapi.model.output` was `Any` to pyright and mypy, since each module binds its namespaces from `sys.modules` at runtime, which a type checker can't follow. Each module now imports those namespaces under `TYPE_CHECKING` instead, so such fields have their real types. Runtime behaviour is unchanged. Type-checking a generated client's callers may report errors that `Any` hid.
- **Python clients write request headers as they go on the wire**: a `datetime` header as RFC 3339 (`2026-01-01T00:00:00Z`), where `str()` gave `2026-01-01 00:00:00+00:00`, and an enum header as its value, where it gave `Color.RED`.
- **Python clients send a timestamp back exactly as they received it.** chrono writes nanoseconds (`2026-11-19T10:20:30.123456789Z`, as `Utc::now()` gives on Linux); Python's `datetime` holds microseconds, and pydantic silently dropped the rest, so a timestamp sent back as a version token, cursor or key no longer matched. `chrono::DateTime` and `chrono::NaiveDateTime` fields are now `reflectapi_runtime.ReflectapiDateTime`, an annotated `datetime`, so any `datetime` can still be assigned. A value read from the wire is a `WireDateTime`, a `datetime` that writes back the exact text it was read from, in bodies and headers. A new value, from arithmetic, `replace()` or your own code, is written as before. `std::time::Duration` gets the same treatment: a `ReflectapiDuration` read from the wire is a `WireDuration`, a `timedelta` truncated to the microsecond (it was rounded, so 1.999999999s became 2s) that writes back the exact `secs` and `nanos`. A duration beyond `timedelta.max`, such as `Duration::MAX`, reads as `timedelta.max` where it used to raise `OverflowError`, and a bare `timedelta` request body is now sent as `{secs, nanos}`. Generated clients need the matching `reflectapi-runtime`. ([#243](https://github.com/thepartly/reflectapi/issues/243))
- **Codegen in wasm returns an error instead of trapping** when asked to format or type-check, which need processes the host must run. With `typecheck`, TypeScript and Rust codegen panicked in `std::env::temp_dir()`. With `format`, every generator failed, Python by default; Python now falls back to its basic formatting, as it does when `ruff` isn't installed. Without them, codegen in wasm gives the same files as natively. ([#237](https://github.com/thepartly/reflectapi/issues/237))
- **Python writes a `#[serde(transparent)]` struct with a named field as the value it wraps**, as serde does. `#[serde(transparent)] struct Name { inner: String }` was a model expecting `{"inner": "..."}`, so a response holding `"..."` failed validation and a request sent the object. A newtype struct was already written this way, but a generic one, such as `Newtype<Point>`, was typed `Any`; it is now `Point`.
- **TypeScript compiles when the schema has a type named `Record`.** A map is now `{ [key in K]: V }` rather than `Record<K, V>`, which a `Record` type in the same namespace shadowed, failing with "Type 'Record' is not generic". The two types are the same.
- **OpenAPI lets an adjacently tagged unit variant leave out its content key**, as serde does: `#[serde(tag = "t", content = "c")]` writes `Unit` as `{"t": "Unit"}`, which the spec rejected by requiring `c`.
- **OpenAPI describes a request-headers type with a `#[serde(flatten)]` field**, such as the docs' `PetsUpdateHeaders`: each header it reads, its own and the flattened type's, is a header parameter, required when every request has it. OpenAPI generation panicked with "header type is a struct" for any route whose headers flattened a field. The builder, which forwards the headers to the handler, and OpenAPI now find them the same way.
- **A flattened request-headers field that holds something other than a struct is a build error** in both build modes, naming the field. Before, an enum or a type missing from the schema gave no headers, so the handler never had them. A struct, possibly in an `Option` or a `Box`, and `()` are accepted as before.
- **Python models flatten a `Box<T>` as the `T` it holds**, as serde writes it, and a generic type's arguments are filled in when its fields are flattened. Python codegen failed with "cannot flatten primitive type 'std::boxed::Box'".

## 0.25.1

### Fixed

- **A generated Rust client compiles without warnings** in a crate that has no `reqwest` feature, or that doesn't use every item `reflectapi::rt` re-exports. The generated file now allows `unexpected_cfgs` and `unused_imports`.

## 0.25.0

A route's error can set its response's status and headers through `#[derive(reflectapi::StatusCode)]`, stream handlers can wait before they answer, and OpenAPI describes newtype structs as serde writes them. Stream handlers must now be async; see Breaking.

### Breaking

- **A stream route's handler is async**, as a route's is: `stream_route` takes `Fn(S, I, H) -> impl Future<Output = Result<St, E>>`. A handler can now wait, to authorize a request or set something up, before it returns its error or its stream; before, it had to return one at once. Make each stream handler an `async fn`, or return `std::future::ready(…)`. ([#228](https://github.com/thepartly/reflectapi/pull/228))

### Added

- **A route's error can set headers on its response.** `StatusCode` gains `response_headers`, none by default, which the response carries beside the error's status, through the dispatcher and axum: a `retry-after`, a `www-authenticate`. A header reflectapi sets itself, `content-type` or `traceparent`, keeps reflectapi's value. ([#228](https://github.com/thepartly/reflectapi/pull/228))
- **`#[derive(reflectapi::StatusCode)]`** for an error enum: each variant gives its status, `#[reflectapi(status = 404)]`, or takes the status and headers of its one field, `#[reflectapi(transparent)]`. It refuses, as it compiles, a status a route's error must not give: `1xx` to `3xx`; `400`, `405` and `415`, reflectapi's own; `408`, `413`, `414` and `431`, the transport's; and every `5xx` but `500`, on a variant named `InternalError` alone, which must be `output_skip`. See [A route's error](https://thepartly.github.io/reflectapi/getting-started/attributes.html#a-routes-error). ([#228](https://github.com/thepartly/reflectapi/pull/228))
- **A `#[serde(flatten)]` field of a request-headers type declares its type's headers**, at any depth, a generic type's arguments filled in, so the handler is given them. Headers several routes read can be one type, flattened into each route's own: `PetsUpdateHeaders { authorization: String, #[serde(flatten)] common: CommonHeaders }` now reads `CommonHeaders`' `x-request-id` too. Before, only the type's own fields were forwarded, and a flattened field was taken for one header named after it. See [Request Headers](https://thepartly.github.io/reflectapi/clients/index.html#request-headers). ([#228](https://github.com/thepartly/reflectapi/pull/228))

### Fixed

- **OpenAPI describes a newtype struct as the value it wraps**, as serde writes it. `struct UserId(Uuid)` was a one-element array (`"prefixItems": [...]`), so a client generated from the spec sent `["..."]` where the server expects `"..."`; the demo's `pets.create` request body, `PetsCreateRequest(Pet)`, was `[Pet]` instead of `Pet`. Unit structs, which the schema describes as a newtype of `()`, are now `null` instead of `[null]`. Generated Rust, TypeScript and Python clients already treated newtypes this way and are unchanged. ([#217](https://github.com/thepartly/reflectapi/pull/217))
- **Flattening a newtype struct** works in Python and OpenAPI. Serde writes `#[serde(flatten)] w: Wrapper`, where `struct Wrapper(Inner)`, as `Inner`'s keys next to the parent's, and `Option<Wrapper>` as all of them or none. Python codegen failed with "cannot flatten 'Wrapper' into a model", and OpenAPI described the group with the one-element array above, which no object matches. ([#217](https://github.com/thepartly/reflectapi/pull/217))
- **Flattening a newtype or `#[serde(transparent)]` struct that wraps an enum** generates the same Python model as flattening the enum: its tag and fields sit on the parent, as serde writes them. Python decided by the wrapper's own type, so it generated a nested field the wire never has. Schemas built with `fold_transparent_types()` weren't affected for transparent wrappers. ([#217](https://github.com/thepartly/reflectapi/pull/217))
- A single-field tuple variant whose field has a serde rename, such as `A(#[serde(rename = "foo")] u32)`, is a newtype in OpenAPI variants and Python models, as serde writes it; it was described as an object with a `foo` key. This shipped in 0.24.0 without an entry. ([#212](https://github.com/thepartly/reflectapi/pull/212))

## 0.24.0

Generated clients keep decoding responses after the server removes a deprecated field, and Python clients reject a `None` the server can't read before sending it. TypeScript and Rust code that reads a deprecated response field must now handle its absence; see Breaking.

### Breaking

- **Deprecated fields of response-only types are optional in generated clients.** Generated clients decode responses after the server removes a deprecated field. Every generator now treats a deprecated field of a response-only type as optional: Python reads it as `None` and types a non-`Option` field `T | None`, TypeScript marks it `?:`, the Rust client types it `Option<T>`, unless it already is one, and OpenAPI leaves it out of `required`. Before, a client generated while the field was deprecated failed to decode every response once the server dropped it, although the client never read it. TypeScript and Rust code that reads such a field must now handle its absence. Types also used in requests keep deprecated fields required, because the server may still require them until it removes them. That includes the response copy `output::X` of a type split by direction, because clients send back what they read. So do types the client decodes by trying them in turn: untagged enums and untagged variants, the type behind a flattened `Option`, and every type these reach. There, an optional field could change what a payload decodes as. ([#218](https://github.com/thepartly/reflectapi/pull/218), [#225](https://github.com/thepartly/reflectapi/pull/225))

### Fixed

- A generated Python model rejects an explicit `None` for an omittable field whose type serde can't read from `null`. Since 0.21 the client sends an explicit `None` as `null`, which the server refuses, so `Model(page=None)` for a `#[serde(default)] page: Page` failed with a 400. It now raises a `ValidationError` where the model is built. Leaving the field out is unchanged. Whether a value may be `null` is now part of the shared field contract and is decided from the schema, not from Python's rendered annotation. Before, only primitives and containers were checked. Now these reject `null` too: structs with fields, tuple structs, tagged enums, newtypes and wrappers such as `Box` of those, and primitives such as `chrono::DateTime`, `uuid::Uuid` and `url::Url`. Unit structs, untagged enums with a variant that accepts `null`, newtypes of an `Option`, generic parameters and fields with a custom codec on their side (`deserialize_with` in a request, `serialize_with` in a response), including a newtype's inner field, still accept `None`. ([#219](https://github.com/thepartly/reflectapi/pull/219))
- A generated Python module with an omittable field of a unit type, `()` or a unit struct, imports again. The field was annotated `None | None`, which Python can't evaluate, so importing the module raised `TypeError`. It is now `None`. ([#220](https://github.com/thepartly/reflectapi/pull/220))
- A generated Rust client compiles when a type it deserializes has an optional field whose generated type lacks `Default`, such as a `#[serde(default)] memo: Memo` whose `Memo` implements `Default` only on the server. The field got `#[serde(default)]`, which needs `Default` on the generated type, and generated types derive it only when configured to. Such a field is now `Option<Memo>`: `None` leaves the key out and the server applies its default. Fields whose generated type derives `Default`, through `base_derives` or the type's `additional_derives`, are unchanged, and so are fields of request-only types, which the client only serializes. ([#221](https://github.com/thepartly/reflectapi/pull/221), [#223](https://github.com/thepartly/reflectapi/pull/223))

## 0.23.0

Keep idle stream routes open through proxies and load balancers: a server can now write a Server-Sent Events comment whenever a stream has sent nothing for an interval, set for the whole server or per route. See [Keep idle streams open](https://thepartly.github.io/reflectapi/serving/axum.html#keep-idle-streams-open). Generated Python models also describe their wire shape in their JSON schemas. `reflectapi::axum::into_router` takes a new settings argument, and Python clients need the matching runtime; see Breaking.

### Breaking

- **`reflectapi::axum::into_router` takes `RouterSettings`** before the callback. Pass `RouterSettings::default()` to serve as before: `into_router(state, routers, RouterSettings::default(), cb)`. ([#215](https://github.com/thepartly/reflectapi/pull/215))
- **Python clients generated by 0.23 need `reflectapi-runtime` 0.23.** They call the runtime's new JSON schema helpers (`externally_tagged_json_schema`, `flattened_enum_json_schema`, `known_variants_json_schema`), so a client with an externally tagged, open or flattened enum fails to import with an older runtime. Upgrade the runtime when you upgrade the CLI. ([#210](https://github.com/thepartly/reflectapi/pull/210))

### Keep idle streams open

Proxies and load balancers close a connection that sends nothing for a while, often after 60 to 120 seconds. A stream route that only emits on change, such as a feed of updates, was then torn down and reconnected over and over, and each reconnect repeated the handler's connect work: authentication, an initial snapshot. A server can now write an SSE comment (`:` and a blank line) whenever a stream has sent nothing for an interval. ([#214](https://github.com/thepartly/reflectapi/issues/214), [#215](https://github.com/thepartly/reflectapi/pull/215))

```rust
let settings = reflectapi::axum::RouterSettings::default()
    .sse_keep_alive(Duration::from_secs(15), tokio::time::sleep);
let app = reflectapi::axum::into_router(state, routers, settings, |_name, router| router);
```

- **Off by default.** Without it, servers send exactly the bytes they did before.
- **Busy streams are unchanged.** The interval restarts after every event and every comment, and nothing is written after a stream ends or fails.
- **No client or schema change.** Comments are part of the SSE spec, and every generated client (TypeScript, Python, Rust) already ignores them; tests now cover each one.
- **You pass the timer**, because reflectapi depends on no async runtime: `tokio::time::sleep` on tokio, `worker::Delay::from` on Workers.

A stream route can override the server's interval, or turn keep-alive off with `Duration::ZERO`. It changes only how the route is served, and setting it on a route that isn't a stream route is a build error:

```rust
builder.stream_route(watch_jobs, |b| b.name("jobs.watch").sse_keep_alive(Duration::from_secs(5)))
```

`RouterSettings::sse_timer(sleep)` supplies the timer without a server-wide interval, so only the routes that set one write comments. `into_router` panics at startup if a route sets an interval and there is no timer.

Servers other than axum wrap the frames themselves: `reflectapi::dispatch::sse_frames(items)` frames a stream reply, `keep_alive(frames, interval, sleep)` adds the comments, and `Dispatcher::sse_keep_alive(path)` returns a route's own interval. Leave keep-alive off when the host or a proxy in front already sends heartbeats: a timer of the app's own keeps the instance busy and, on Workers, stops a Durable Object from hibernating. See [Integrating Other Servers](https://thepartly.github.io/reflectapi/serving/other-servers.html) and [Idle streams on Workers](https://thepartly.github.io/reflectapi/serving/workers.html#idle-streams).

### Fixed

- Generated Python models describe the wire in their JSON schemas, in both validation and serialization mode. Pydantic builds a schema from a model's fields and never runs its custom validators or serializers, so classes that reshape the wire advertised their Python fields instead ([#210](https://github.com/thepartly/reflectapi/pull/210)):
  - Externally tagged enums showed each variant's class, such as `{field_0, field_1}` for a tuple variant, instead of `"Unit"`, `{"Tuple": [a, b]}`, `{"Newtype": value}` and `{"Struct": {...}}`.
  - Structs with a flattened enum showed a required nested `value` property instead of the enum's keys next to the struct's own. A flattened enum of unit variants only is one `{"Tag": null}` object per variant, as serde writes it, and the model now accepts that value.
  - Open enums listed their client-side unknown case as an object with `tag` and `raw`. They are now described by their known variants, as the server's schema describes them, and the unknown case's schema matches nothing.
- A flattened unit variant of an externally tagged Python enum serializes as `"Unit": null`, as serde writes it, instead of failing. ([#210](https://github.com/thepartly/reflectapi/pull/210))
- A generated Python model that flattens a `#[serde(transparent)]` struct with a named field now has the keys of the struct it wraps, as serde writes them. It had the wrapper's field instead, so the model rejected the server's responses and sent the wrong request body. Schemas built with `fold_transparent_types()` weren't affected. ([#211](https://github.com/thepartly/reflectapi/pull/211))
- Flattening a type the schema can't describe as keys, such as a tuple struct, is now a Python codegen error. It used to generate a field named `0`, which isn't valid Python. ([#211](https://github.com/thepartly/reflectapi/pull/211))

## 0.22.1

Generated Python models with omittable fields keep their JSON schema in serialization mode, so FastAPI apps that return them publish typed OpenAPI response schemas again. Upgrade `reflectapi-runtime`; generated code is unchanged.

### Fixed

- `ReflectapiPartialModel`'s serializer no longer declares `return_type=dict[str, Any]`. Pydantic used that declared type as the model's serialization-mode JSON schema, so every partial model collapsed to `{"type": "object", "additionalProperties": true}`, and FastAPI response schemas (split input and output schemas, the default) lost their properties. Serialized output is unchanged. ([#208](https://github.com/thepartly/reflectapi/pull/208))

## 0.22.0

Serve a reflectapi API from runtimes that bring their own HTTP server, such as Cloudflare-compatible Workers, and build the schema only where it is needed. See [Serving with celld and Cloudflare Workers](https://thepartly.github.io/reflectapi/serving/workers.html) and [Integrating Other Servers](https://thepartly.github.io/reflectapi/serving/other-servers.html). `Builder::default()` may need a type annotation, and the `axum` feature no longer enables axum's default features; see Breaking.

### Breaking

- **`Builder::default()` is generic over the build mode.** A call that nothing else pins to a mode no longer compiles ("cannot infer type for type parameter `M`"). Use `Builder::new()`, `Builder::<S>::default()`, or a `Builder<S>` return type or annotation, which all select `WithSchema`.
- **The `axum` feature no longer enables axum's default features**, which pulled in tokio networking. Enable the axum features your server uses in your own `axum` dependency, for example `axum = { version = "0.8", features = ["tokio", "http1"] }`.

### Dispatch without axum

`reflectapi::dispatch::Dispatcher` routes requests to the handlers of built routers, by path and method, exactly as `reflectapi::axum::into_router` serves them (including `405` replies with `allow`; it does not answer `HEAD`, which axum does for readonly routes by running the `GET` handler), and returns a `Reply`: a complete response, or the items of a stream route, which `dispatch::sse_event` frames as Server-Sent Events. It needs only the `builder` feature and builds for `wasm32-unknown-unknown`. The axum adapter now runs on the same request path.

### Build modes: the schema at build time, the routes at runtime

`Builder` takes a build mode, `Builder<S, M = WithSchema>`. `WithSchema` builds the schema and the routes, as before. `DispatchOnly` builds only the routes: only request-headers types are reflected, for the names of the headers to forward, so serving does almost no schema work at startup and the reflection code of every other type is not linked. Define the API once, generic over `M: BuildMode`, starting from `Builder::default()`; `Builder::new()` still creates a `WithSchema` builder, so existing code is unchanged.

```rust
pub fn api<M: reflectapi::BuildMode>() -> reflectapi::Builder<AppState, M> {
    reflectapi::Builder::default().route(pets_list, |b| b.name("pets.list"))
}

let (schema, _) = api::<reflectapi::WithSchema>().build()?; // build step: codegen, CI
let routers = api::<reflectapi::DispatchOnly>().build()?;   // serving
```

### Event ids for stream routes

A stream route can give its events Server-Sent Events ids, so that a client, or a server or proxy resuming the stream for it, can continue after the last event it received: the handler yields each item wrapped in `reflectapi::Event`, and the route declares the `last-event-id` request header to read the id back. Items that are not wrapped are sent as before, and the schema and generated clients are unchanged: they show only the item. See [Streaming Endpoints](https://thepartly.github.io/reflectapi/clients/index.html#streaming-endpoints).

```rust
fn pets_events(state: AppState, _: reflectapi::Empty, headers: Headers)
    -> Result<impl Stream<Item = reflectapi::Event<PetEvent>>, Error>
{
    let events = state.events_after(headers.last_event_id.as_deref());
    Ok(events.map(|event: PetEvent| reflectapi::Event::new(event.seq, event)))
}
```

- For integrations of `reflectapi::dispatch`: a `Reply::Stream` item is an `Event<String>`, the serialized item and its id, and `dispatch::sse_event` takes an `&Event<String>` and writes the `id:` line before the `data:` lines.
- An event's id is a `reflectapi::EventId`. Integers and `uuid::Uuid` convert to one as is; a string goes through `EventId::new`, which returns an `InvalidEventId` error if it contains a line break or NUL, so the handler sees the error instead of the stream ending.

### Fixed

- A struct that flattens a plain `Option<T>` (no `skip_serializing_if`) is described correctly in generated Python models and OpenAPI. Serde writes all of an optional flattened group's keys or none of them, whatever the field's attributes. The Python response model made the group's fields required, so a valid response without them failed validation; Python models now accept the group's fields together or not at all. OpenAPI described the group as `oneOf: [null, T]`, which rejects an object without the group's keys; it is now `oneOf: [T, { not: { anyOf: [{ required: [<key>] }, ...] } }]`, either a valid `T` or an object with none of the group's keys.
- A request headers type with a field name that is not a valid header name is now a `BuildError` instead of a panic.
- An error returned by a stream handler before its stream opens is sent with `content-type: application/json` instead of `text/event-stream`, and a failure to serialize it is a `500` instead of a panic.
- `reflectapi-schema`'s `glob` support is enabled only through reflectapi's `glob` feature (on by default), instead of always.

### Changed

- Codegen derives a flattened field's presence from one shared rule: a flattened field has no key of its own, so its group is optional exactly when its type is an `Option`, whatever its `default` or `skip_serializing_if`. The Rust, Python and OpenAPI generators use it; generated Rust and TypeScript output is unchanged.

## 0.21.1

Flattened optional fields in generated Rust SDKs are `std::option::Option<T>` again, and `Builder::build` rejects a flattened `reflectapi::Option`. Regenerate Rust SDKs generated with 0.21.0.

### Fixed

- Generated Rust request fields that are both optional and `#[serde(flatten)]` stay `std::option::Option<T>`. 0.21.0 typed them as `reflectapi::Option<T>`, which serde cannot flatten, so deserializing such a type failed with "can only flatten structs and maps". A flattened field has no key of its own, so it has no omitted-versus-null distinction to preserve. Regenerate Rust SDKs generated with 0.21.0.
- `Builder::build` rejects a `#[serde(flatten)]` field of type `reflectapi::Option<T>`, pointing to `Option<T>`. Such a type never deserialized.

## 0.21.0

Field presence now follows Serde in each direction, so a type used in both directions may generate separate input and output models, and Rust SDK optional nullable request fields become `reflectapi::Option<T>`. Generated Python packages are also typed for checkers. Regenerate SDKs and upgrade the Python runtime to 0.21.0 alongside them.

### Breaking

- **Python requests send an explicit `None` as `null`.** Requests used to drop every `None` (`exclude_none`); they now drop only unset fields (`exclude_unset`). Code that passed `None` to mean "leave this out" now sends `null`, which the server refuses for a field that isn't an `Option`. Leave such fields unset instead. This entry was listed under Fixed when 0.21.0 was released. A later release makes generated models reject that `None` when they're built.

### Fixed

- Field presence now follows Serde in each direction. Plain named `Option<T>` and `reflectapi::Option<T>` input fields accept omission without `#[serde(default)]`; response fields remain required unless serialization may skip them. Custom deserializers without a default keep input fields required. Reflection resolves presence before schema consolidation and transforms, so Rust, TypeScript, Python and OpenAPI use the same contract. A type used in both directions may now generate separate input and output models; regenerate SDKs and update affected type imports.
- Generated Rust named optional nullable request fields use `reflectapi::Option<T>` so `Undefined`, `None` and `Some(value)` serialize as omission, null and a value respectively. This changes affected Rust SDK field types from `std::option::Option<T>`; use `reflectapi::Option::Undefined` to omit a key and `reflectapi::Option::None` to send null.
- Python request serialization now omits unset model fields and preserves explicitly supplied `None` as JSON `null`, recursively, including aliases and models inside lists or dictionaries. Generated Python fields with known non-nullable primitive or container types reject explicit null while allowing omission. Unset non-null Pydantic defaults are also omitted; explicitly supply a default value to send it. Upgrade the Python runtime alongside regenerated clients.
- Generated Python packages and the `reflectapi-runtime` package now ship a PEP 561 `py.typed` marker. mypy and pyright otherwise treat an installed package as untyped and ignore its annotations, deprecations included; ty reads them either way. A project that added its own marker after codegen can drop it.
- Generated Python clients declare the type of each namespace attribute (`self.pets: PetsClient = PetsClient(self)`). Without the declaration, ty inferred `Unknown | PetsClient` for `client.pets` and so reported no `deprecated` diagnostic for any call through it, `@deprecated` methods included.
- Schema format: `Field` records additive `serialize_with` and `deserialize_with` flags (omitted when false). Exhaustive Rust `Field` literals need these fields. Existing JSON schemas retain their declared requiredness; re-export the schema to obtain corrected directional presence.

## 0.20.1

Two code generation fixes. Regenerate SDKs and OpenAPI specs to pick them up; the Python runtime changes only its version.

### Fixed

- **OpenAPI:** each internally tagged enum variant's branch now has a `title`, the variant's tag value. This covers a variant that wraps an untagged enum, whose branch is a `oneOf`. A newtype variant wrapping a struct now takes the tag value as its title instead of the struct's name, as named-field variants already did, so two variants wrapping the same struct no longer share one title. Diff tools such as oasdiff pair `oneOf` branches by title and otherwise by content, so a change nested anywhere inside a variant was reported as the variant removed.
- Codegen no longer rejects `#[serde(other)]` on an externally tagged response enum whose variants are all units, such as a `rename_all = "snake_case"` string enum with an `Unknown` catch-all. 0.20.0 accepted the fallback only on internally and adjacently tagged enums, although Serde honours it here too. Generated clients now decode an unknown string, or `{"tag": null}`, to the fallback variant, as Serde does: Rust keeps `#[serde(other)]`, TypeScript maps the value in its response decoder, and the Python `str` enum gains a `_missing_` hook. External enums with fields are still rejected.

## 0.20.0

Response SDKs can now preserve unfamiliar enum variants, and deprecations carry release versions and calendar dates across all SDKs and OpenAPI. This release also repairs recursive generic OpenAPI references. Regenerate SDKs and upgrade the Python runtime to 0.20.0 to use the new decoding behavior.

### Deprecation dates

Deprecated routes, fields and enum variants can now say which release deprecated them, when they were deprecated and when they may be removed, and generated clients and OpenAPI specs show all three. See [Deprecations](https://github.com/thepartly/reflectapi/blob/main/docs/src/getting-started/deprecations.md).

```rust
#[derive(serde::Deserialize, reflectapi::Input)]
struct Request {
    #[deprecated(since = "2.3.0", note = "Use `shape` instead.")]
    #[reflectapi(deprecated_since = "2026-10-01", sunset = "2026-11-01")]
    radius: Option<f64>,
}

builder.route(handler, |b| {
    b.name("items.old")
        .deprecation_note("Use items.current instead.")
        .deprecated_in("2.3.0")
        .deprecated_since("2026-10-01")
        .sunset("2026-11-01")
})
```

- **Schema:** `Function`, `Field` and `Variant` have `deprecated_in` (a free-form release such as `2.3.0`), `deprecated_since` and `sunset` (`YYYY-MM-DD`), and `Variant` has `deprecation_note`. All are omitted from the JSON when unset, so existing schemas serialize unchanged. `deprecation()` returns them together, and a release or dates without a note still mark the item deprecated.
- **Derive:** `#[deprecated]` is now read on enum variants as well as fields. `since` in `#[deprecated(since = "..")]` is kept verbatim as the release, and `#[reflectapi(deprecated_since = "..")]` and `#[reflectapi(sunset = "..")]` set the dates. A malformed date, a sunset before the deprecation date, or dates on an item without `#[deprecated]` are compile errors, and so is a non-string deprecation note, which used to panic the macro.
- **Builder:** `RouteBuilder::deprecated_in`, `RouteBuilder::deprecated_since` and `RouteBuilder::sunset`. `Builder::build` fails on malformed route dates.
- **OpenAPI:** `x-deprecated-in`, `x-deprecated-since` and `x-sunset` next to `deprecated: true` on operations, properties, header parameters and response headers. Schemas of deprecated enum variants are marked `deprecated: true` with the same extensions.
- **Rust clients:** `#[deprecated(note = "..")]` with the release and dates in the note, on functions, fields and now variants.
- **TypeScript clients:** the release and dates are in the `@deprecated` text, and deprecated variants get `@deprecated` on their union member and, for externally tagged variants with fields, on the tag key.
- **Python clients:** deprecated methods are decorated with `typing_extensions.deprecated(..., category=None)` (PEP 702), so pyright and mypy report call sites; the runtime `DeprecationWarning` is unchanged. Deprecated fields now render as `Field(deprecated=...)`, so Pydantic warns when they are read. The runtime requires Pydantic 2.10 or newer (2.12 on Python 3.14) and `typing-extensions>=4.5`.

Messages read like `Deprecated in 2.3.0, since 2026-10-01; removal after 2026-11-01. Use items.current instead.`

### Upgrade notes

- **`reflectapi-schema`:** `Function`, `Field` and `Variant` have new public fields. Code that constructs them with a struct literal must add them, or use `::new` with `..`.
- **`reflectapi::codegen::openapi`:** `Schema` has a new `Deprecated` variant.

### Fixed

- OpenAPI: a generic instantiation that reaches itself, directly (`Tree<T>` with `children: Vec<Tree<T>>`) or through another type (`Outcome<Observation>` where `Observation` contains an enum with an `Outcome<Observation>` variant), no longer produces a `$ref` to a component that doesn't exist, such as `#/components/schemas/Outcome_Observation_`. Such an instantiation is now written to `components.schemas` under that name, with a numeric suffix when another type or instantiation already has it.
- OpenAPI: a struct used both as a request body and as request headers, or a self-referential generic used as request headers, no longer leaves a dangling `$ref`.
- Rust and TypeScript clients: endpoint names containing keywords now generate valid methods and bindings, including Rust 2024's `gen`. TypeScript helper names remain distinct from literal endpoints such as `enum_`; public TypeScript properties and HTTP paths are unchanged.
- Python clients: endpoints with leading or trailing underscores no longer produce an empty method name. Existing underscore and dot grouping is retained.
- Rust clients: a deprecation note containing `"` or `\` no longer produces code that doesn't compile.
- Python clients: field deprecation notes, previously dropped, are now rendered.
- TypeScript clients: a `*/` in a doc comment or deprecation note no longer ends the JSDoc comment early and breaks the generated file.

### Enum evolution

- Opt-in `#[reflectapi(open)]` response enums in Rust, Python, and TypeScript SDKs retain unfamiliar tags and parsed JSON. Generated request enums remain closed; malformed known response variants are never classified as unknown. Tagged representations are supported; untagged and numeric-discriminant enums are rejected with diagnostics. Direct flattening requires internal or adjacent tags, because a flattened external variant cannot be distinguished from a future parent field. An object with a flattened open or fallback enum cannot flatten another enum.

- Generated response SDKs preserve declared `#[serde(other)]` unit fallbacks, including Serde's adjacent unit-content rules. Combining a declared fallback with `open` is rejected so existing fallback behavior is never overridden.

- **`reflectapi-schema`:** `Enum` gains `open` and `Variant` gains `other`. Downstream struct literals must supply these fields, or use `Enum::new` and `Variant::new`. Older serialized schemas remain compatible: omitted flags default to `false` and are omitted again when serialized.
- **Generated clients:** regenerate SDKs to acquire fallback or open-response decoding; already distributed SDKs keep their existing behavior. Regenerated Python clients using either policy need the updated `reflectapi-runtime`. Open response types gain an explicit unknown case, which callers must handle when matching exhaustively. Generated request types remain closed; a type previously shared between requests and responses may now produce separate input and output types.

### Dependency updates

- The Python runtime now requires `anyio>=4.14.2` and `idna>=3.15` to exclude versions affected by TLS hostname validation and input validation advisories.
- Python dependencies now require `httpx>=0.25.2` and `httpcore>=1.0.9` for Python 3.14 compatibility and patched HTTP parsing. Pydantic minimum versions support rebuilding generated generic models, and CI exercises the minimum dependency sets on Python 3.12 and 3.14.
- Rust dependency locks use patched versions of Rustls, OpenSSL, h2 and anyhow. The Rust lock also updates rust_decimal to remove its unused rkyv dependency. The TypeScript demo lock uses patched form-data. Applications with their own Rust dependency locks should update them to pick up these fixes.

## 0.19.0

Clients can now see HTTP status codes and response headers, so retry, back-off and sign-out logic no longer has to parse error strings. Regenerate clients to pick this up.

### Status codes and response headers

#### Status codes on failed calls (TypeScript)

`err.status_code()` returns the HTTP status of the response behind a failed call, including responses that didn't come from the reflectapi server, such as a 502 from a proxy or a 429 from a rate limiter. It is `undefined` when no response arrived (network failure, abort). `Result.unwrap_ok()` now attaches the `Err` as the thrown error's `cause`, so code that only sees the thrown error, such as a query library's retry callback, can classify it:

```ts
retry: (failureCount, error) => {
  if (failureCount >= 2 || !(error.cause instanceof Err)) return false;
  const status = error.cause.status_code();
  // no response at all, rate limited, or upstream unavailable
  return status === undefined || status === 429 || status >= 502;
}
```

Python already exposes this as `ApiError.status_code`.

#### Typed response headers

Declare the response headers clients may read, such as a request ID or `retry-after`, as a struct on the builder. A declaration applies to every route without its own, including routes of nested or extended builders; use `RouteBuilder::response_headers` to declare a different set for one route:

```rust
#[derive(serde::Serialize, reflectapi::Output)]
struct ResponseHeaders {
    #[serde(rename = "x-request-id")]
    request_id: Option<String>,
    #[serde(rename = "retry-after")]
    retry_after: Option<String>,
}

let builder = reflectapi::Builder::new().response_headers::<ResponseHeaders>();
```

- **Successful and failed calls.** The headers apply to both. Declaring a header doesn't mean the server sends it: it may come from infrastructure in front of the server. Handlers can't set response headers yet.
- **Field types.** Fields are `Option<T>`, where `T` is a string on the wire: `String`, a unit-variant enum, a newtype over one, `uuid::Uuid`, `chrono::DateTime`, and similar. `build()` rejects other field types, names that aren't valid lowercase headers, and duplicate names.
- **Schema.** The declaration is stored as `Function::response_headers`.

**TypeScript.** Calls return a `CallResult`, a `Result` with the response attached. Its `Err` has the same accessors:

```ts
const result = await client.pets.list({}, headers);
result.status_code();                 // 200, or undefined if no response arrived
result.headers()?.["x-request-id"];   // typed; null when the header is absent
result.raw_headers()?.get("cf-ray");  // any header, untyped
```

**Python.** `ApiResponse.headers` and `ApiError.headers` hold the declared headers as the generated model. A field is `None` when its header is absent, or when its value doesn't validate. All headers stay available untyped in `.metadata.headers`:

```python
response = await client.pets.list(data, headers=auth)
response.headers.x_request_id
try:
    await client.pets.list(data, headers=auth)
except ApplicationError as e:
    e.status_code, e.headers.retry_after
```

**OpenAPI** documents the headers as optional headers on the `200` and `default` responses. **Rust** generates the headers type but doesn't populate it yet, and generated signatures for routes with declared headers will change when it does.

See [Response Headers](https://thepartly.github.io/reflectapi/clients/#response-headers) in the client docs, which include a `retryDelay` example that honours `retry-after`.

### Upgrade notes

- **TypeScript:** generated methods now resolve to `CallResult<T, E, H>`. It's a `Result` subclass, so existing `Result<T, Err<E>>` annotations and code keep working. `AsyncResult` gains an optional third type parameter for the declared headers, and `Err` an optional second. `result.map(...)` keeps the response; `map_err` returns a plain `Result`.
- **Python:**
  - Streaming methods now return `ApiStream` / `AsyncApiStream` instead of a bare generator. They're `Iterator` / `AsyncIterator`s with `close()` / `aclose()`, so `for` / `async for` code is unaffected, but generator-only methods such as `send()` are gone. Their `metadata` and `headers` are set once iteration starts.
  - `ApiResponse` gains an optional third type parameter.
- **`reflectapi-schema`:** `Function` has a new public field, `response_headers`. Code that constructs `Function` with a struct literal must add it, or use `Function::new`.

### Fixed

- TypeScript clients: `Err.toString()` now shows the message for network failures (`Other Error: TypeError: fetch failed`) instead of `Other Error: {}`.
- TypeScript clients: if reading a response body fails partway through, the resulting `other_err` keeps the response's status.
- TypeScript clients: a request body that can't be serialized (e.g. one containing a `BigInt`) now returns an `other_err` instead of throwing synchronously, as streaming endpoints already did.
- Python runtime: a `ValidationError` for a received response whose body doesn't parse or validate now carries the response's `metadata` and declared headers, so `status_code` is available.

## 0.18.0

### Breaking

- **Field transform callbacks now receive the whole field.** `#[reflectapi(transform = ...)]`, `input_transform` and `output_transform` now take a callback `fn(&mut reflectapi::Field, &reflectapi::Typespace)` instead of `fn(&mut reflectapi::TypeReference, &reflectapi::Typespace)`, so a transform can change `required`, `hidden` and other field metadata as well as the type. Existing callbacks no longer compile. In transform attributes, replace `reflectapi::TypeReference::fallback_recursively` with `reflectapi::transforms::fallback_recursively`; the `TypeReference::fallback_recursively` method itself is unchanged for direct calls. Change custom callbacks to take `&mut Field` (the type is `field.type_ref`).
- **Python codegen: untagged enum variants now match serde's wire format.** Newtype variants serialize as the bare inner value, tuple variants as arrays, and unit variants as `null`. Previously each was wrapped in an object with `value`/`field_N` keys, so the server rejected those requests and valid responses failed validation. These variants are now `RootModel`s: pass the plain value or construct one positionally (`ReadinessIdentifierOem("1HG…")`), and read `.root` instead of `.value`/`.field_0`. Generic untagged enums, which previously failed at import, are now emitted as a PEP 695 `type` alias. Regenerate clients to pick this up.

### Added

- New `reflectapi::transforms` module with built-in field transforms: `fallback_recursively`, `make_required`, `make_nonnullable` and `make_required_and_nonnullable`. These change how a field is presented in the schema and generated clients (e.g. a Rust `Option<T>` populated by middleware can be exposed as a required `T`). See the attributes reference for the difference between required and nullable.

### Fixed

- **Security:** instrumented Rust clients (`--instrument`) no longer record request bodies and headers as tracing span fields. The generated `#[tracing::instrument]` attribute now uses `skip_all`, so credentials in request payloads (passwords, tokens) can no longer reach logs in cleartext via their `Debug` output. Spans are still named after the endpoint path. Regenerate clients to pick this up.
- Python runtime: responses with a `Content-Encoding` (gzip, br, zstd) no longer fail with `NetworkError: ... incorrect header check`. The runtime rebuilt an `httpx.Response` from the already-decoded body while keeping the compression header, so httpx decompressed it a second time; response parsing now reads the transport body directly. Custom `transport.Client` implementations must return the decoded body, as `httpx.Response.content` provides. When a custom transport supplies no wire-level `raw` response, `TransportMetadata.raw_response` is a synthetic `httpx.Response` without `Content-Encoding`/`Content-Length`; `metadata.headers` still has the original wire headers.
- Generated Python clients now type-check under pyright. `ApiResponse`'s error type parameter defaults to `Any`, both type parameters are covariant, and the internal `_make_request` overloads accept the arguments generated clients pass. `reflectapi-runtime` declares `typing-extensions` as a direct dependency. These are typing-only changes; runtime behaviour is unchanged.

## 0.17.6

- New `#[reflectapi(hidden)]` field attribute: the field stays in the schema (marked `"hidden": true`) and remains functional at runtime (e.g. header extraction by the axum adapter), but is excluded from generated clients, documentation, and OpenAPI specs. Not allowed on unnamed (tuple) fields, since removing a positional element would shift indices and break wire compatibility.
- Python codegen now emits nullable `Option<T>` fields as optional keys (`T | None = None`) in the per-variant models generated for structs with a flattened internally-tagged enum, matching the standalone-struct behavior. Previously such fields were required keys, so deserializing a valid payload that omitted the key (serde drops `None` values) raised `pydantic.ValidationError: Field required`. Doubled `str | None | None` annotations in the same paths are also fixed.
- Python codegen is now snapshot-tested by the same builder test samples as the other language backends.
- Python package codegen now emits sibling submodule imports in dependency order, so Python 3.14/Pydantic can import generated packages where one sibling model annotation references another sibling namespace.
- Rust codegen snapshot typechecking now handles macOS proc-macro library names instead of assuming Linux-style `.so` files.

## 0.17.5

Python client generation improvements:

- Python codegen still falls back to basic formatting when Ruff is not installed, but now reports a clear error — including the formatter's own exit status and output — if `ruff format` is available and fails; pass `--format=false` to skip external formatting.
- Multi-field Rust tuple structs now generate valid Python `RootModel[tuple[...]]` models instead of invalid numeric field names.
- Generated Python clients with nested namespaces now import cleanly when models refer to parent or sibling namespaces, including cases like `offer_rules.InsurerCategory`.
- Namespace names containing characters that are not valid in Python identifiers, such as dashes or leading digits, now generate valid Python classes.
- Fixed generated clients silently using the wrong class when a sub-namespace defined a type whose name matched a top-level type (e.g. a top-level `IfConflictOnUpdate` and a `nomatches::IfConflictOnUpdate`). The two were emitted as separate classes sharing one name, so a value built with one was rejected by the other at runtime with a confusingly self-identical pydantic validation error. Each logical type now resolves to a single class: when names would clash, the sub-namespace type is exposed under a namespace-qualified name (e.g. `nomatches.NomatchesIfConflictOnUpdate`) while the short name (`nomatches.IfConflictOnUpdate`) refers to the top-level type.
- Schemas with a root namespace named `sys` no longer conflict with Python's standard `sys` module.
- Re-running `reflectapi codegen` into an existing output directory now removes generated files from older schemas while preserving hand-written files.

## 0.17.4

Python client codegen fixes:

- Doc comments with literal quotes are emitted without source-level escape sequences in generated Python docstrings.
- Referenced child namespaces are imported and rebound before generated model classes are defined, so nested namespace aliases resolve consistently during Pydantic model rebuilds.
- Generated Python namespace/model snapshots now cover deferred rebuild ordering and nested namespace references.

## 0.17.3

Promotes the 0.17.3-alpha.1 work to stable and adds one OpenAPI codegen fix on top:

- **Root-level `Box<T>` (and other transparent pointer wrappers) now resolve in OpenAPI output.** A function taking or returning `Box<TreeNode>` previously emitted `$ref: #/components/schemas/Box<TreeNode>` — a name nothing in the spec registered. The converter now unwraps transparent pointer primitives (`Box`, `Rc`, `Arc`, `Cow`, ...) at the type-reference level so the ref points at the real component. Primitives that carry their own OpenAPI representation (`chrono::DateTime`, `HashSet<T>`, `usize`, ...) are left untouched.
- **Doc descriptions are scrubbed of embedded `<details><summary>JSON schema</summary>` blocks.** These are useful as human-readable annotations in Rust source but leaked into `info`, `paths`, and component `description` fields in the generated spec.

See the alpha.1 notes below for the rest of the 0.17.3 changes (Python `ReflectapiPartialModel`, TS SSE flush, etc.).

## 0.17.3-alpha.1

### Python — partial fields without a wrapper class

The hand-rolled `ReflectapiOption[T]` runtime class is gone. Generated clients now express `reflectapi::Option<T>` fields as plain `T | None` on a `ReflectapiPartialModel` base class, with the absent-vs-null distinction carried by Pydantic's `model_fields_set`:

```python
# Field omitted from the wire if you don't pass it
Item(name="rex").model_dump_json()             == '{"name":"rex"}'

# Null on the wire if you pass None explicitly
Item(name="rex", kind=None).model_dump_json()  == '{"name":"rex","kind":null}'

# "Was this field on the wire?" — analogue of TypeScript `obj.kind !== undefined`
"kind" in item.model_fields_set
```

Migration for hand-written consumer code that touched the wrapper API:

| Before | After |
|---|---|
| `ReflectapiOption(Undefined)` | don't set the field |
| `ReflectapiOption(None)` | `field=None` |
| `ReflectapiOption(value)` | `field=value` |
| `opt.is_undefined` | `"field" not in model.model_fields_set` |
| `opt.is_none` | `model.field is None and "field" in model.model_fields_set` |
| `opt.unwrap_or(default)` | `model.field if "field" in model.model_fields_set else default` |

The runtime drops `ReflectapiOption`, `Undefined`, `Option`, `some`, `none`, `undefined`, and `serialize_option_dict`. `ReflectapiDuration` is added as the wire-format adapter for `std::time::Duration` (`{secs, nanos}` ↔ `timedelta`).

Other Python codegen fixes in the same pass:

- `Vec<u8>` renders as `list[int]` to match serde's default JSON shape (was `bytes`, which Pydantic rejected against the wire form).
- `PhantomData<T>` fields are dropped from generated models (Rust-only type marker, no wire data).
- `std::tuple::TupleN` types render as Python `tuple[…]`.
- Field names that exact-match Pydantic methods (`model_dump`, `schema`, `json`, …) are renamed with a trailing underscore and aliased to the wire name; `model_*` field prefixes work without warnings via `protected_namespaces=()`.
- `_rebuild_models()` raises a structured `RuntimeError` listing every model whose annotations don't resolve, instead of silently swallowing the failures.

### TypeScript — SSE final-event flush

The generated `__EventSourceParserStream` gains a `flush()` that feeds `'\n\n'` to the parser on stream close. Without it, a server that closes the connection immediately after the final `data:` line — without the spec's trailing blank-line terminator — silently dropped the last event. Regenerated clients pick up the fix.

### Rust

No generated-code changes.

### Internals

- OpenAPI codegen now tracks in-progress conversions by full monomorphization, so generic self-referential types no longer recurse forever.
- `reflectapi-derive` reads `#[doc]` literals via `LitStr::value()` so doc comments with literal quotes land in the schema without source-level `\"` escaping.

## 0.17.2 — transport-shape refactor

The Rust, TypeScript, and Python clients now share a single `Request` DTO shape: `{ path, headers, body }`. The base URL lives on the transport, not on the generated `Interface`.

### Rust

The trait gained a `base_url` method and `Request::url` was renamed to `Request::path`:

```rust
pub trait Client {
    type Error;
    fn base_url(&self) -> &Url;
    fn request(
        &self,
        request: Request,
    ) -> impl Future<Output = Result<Response<Self::Error>, Self::Error>>;
}

pub struct Request {
    pub path: String,        // was: url: Url
    pub headers: HeaderMap,
    pub body: Bytes,
}
```

`reqwest::Client` no longer implements `Client` directly — it doesn't carry a base URL. Pick the path that matches your setup:

**Plain `reqwest::Client`, generated crate has a `reqwest` feature.** The generated `Interface::try_new(reqwest::Client, base_url)` convenience constructor keeps working unchanged:

```rust
let api = MyClient::try_new(reqwest::Client::new(), base_url)?;
```

The constructor is gated on the generated crate enabling its own `reqwest` feature (which should re-export `reflectapi/reqwest`). If you don't see `try_new`, this is why.

**`reqwest_middleware::ClientWithMiddleware` (the common path with otel/retry/etc.).** Compose the transport explicitly — there's no convenience constructor for this case because of method-resolution ambiguity:

```rust
let transport = reflectapi::rt::ReqwestMiddlewareClient::try_new(
    mw_client,
    base_url,
)?;
let api = MyClient::new(transport);
```

`ReqwestMiddlewareClient` is a type alias for `ReqwestClient<reqwest_middleware::ClientWithMiddleware>`.

**Custom transport.** Wrap with `ReqwestClient::try_new(...)` (or implement the `Client` trait yourself) and pass the result to `MyClient::new`:

```rust
let api = MyClient::new(
    reflectapi::rt::ReqwestClient::try_new(reqwest::Client::new(), base_url)?
);
```

`ReqwestClient::try_new` returns `Result<Self, reflectapi::rt::UrlParseError>` (a re-export of `url::ParseError`). It rejects URLs that can't have a base (`data:`, `mailto:`, etc.) via `Url::cannot_be_a_base`. There is no infallible `ReqwestClient::new` constructor.

#### `reqwest-middleware` feature implies `reqwest` (alpha.4)

In 0.17.2-alpha.3 enabling only `reqwest-middleware` failed to compile because the wrapper struct lives behind the `reqwest` feature. Fixed in 0.17.2-alpha.4: `reqwest-middleware` now implies `reqwest`. Consumers that already enable both don't need to change anything.

### TypeScript (alpha.4)

Codegen now emits two files: `generated.ts` (the API surface) and `generated.transport.ts` (the transport contract). Most consumers only need `generated.ts`. Custom transports import from the transport submodule:

```ts
import type { Client, Request, Response } from './generated.transport';
```

The bare `Request` / `Response` / `Headers` names live behind the `./generated.transport` import path, so they no longer shadow the DOM globals of the same name when imported from `generated.ts`. See #143 for the rationale.

If your build tooling assumed a single generated file, update it to include the new sibling. Typical pnpm/npm workflows pick it up automatically (the file sits in the same directory).

#### Library API: `typescript::generate` returns multiple files

For consumers calling the codegen library directly rather than through the `reflectapi` CLI, the signature changed:

```rust
// before
pub fn generate(schema: Schema, config: &Config) -> Result<String>;

// after
pub fn generate(schema: Schema, config: &Config) -> Result<BTreeMap<String, String>>;
```

The map is keyed by filename (`"generated.ts"`, `"generated.transport.ts"`). The CLI handles `--output <file>.ts` paths by writing the matching file at the requested path and the sibling in the parent directory; downstream callers wrapping the library should do the same.

### Python

End-user generated clients are unchanged. Authors of custom middleware or transports should target the transport-agnostic types in `reflectapi_runtime.transport` (`Request`, `Response`, `Client`, `AsyncClient`) rather than reaching for `httpx` types directly. They are also re-exported from the top-level `reflectapi_runtime` package.

#### Generic flatten correctness (alpha.4)

Previously, a Rust struct that used `serde(flatten)` over a generic parameter (e.g. `IdentityData<I, D>`, `UpdateOrElse<T, C>`, `InsertManyOrElse<T, C>`) generated a Pydantic model that silently dropped the inner type's wire fields, because the Python codegen couldn't resolve a TypeVar to a concrete struct at class-definition time. With `extra="ignore"` on the model, those fields were also discarded on parse — silent data loss for any endpoint using these patterns.

Fix: the Python codegen now monomorphizes — for each concrete `(struct, args)` instantiation it emits a specialized class with the flatten resolved against the concrete type. The mangled name is `OriginalStruct_Arg1_Arg2…`, e.g. `UpdateOrElse_Pet_Conflict`. Method signatures, namespace classes, and `model_rebuild` lists all use the mangled name consistently. Rust and TypeScript clients are unaffected — they handled this case correctly already (serde at runtime; intersection types at compile time).

The codegen also now hard-fails (rather than silently dropping fields) if it encounters an unresolved flatten target — a defence-in-depth check so any future regression is loud.
