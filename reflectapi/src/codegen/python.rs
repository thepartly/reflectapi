//! Python client generation: [`generate_files`] writes a package whose
//! client calls the API through the `reflectapi-runtime` Python package.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::LazyLock;

use crate::codegen::schema as schema_codegen;
use crate::{Schema, TypeArgument, TypeReference};
use reflectapi_schema::{Function, OutputType, Type};

/// Sanitize text for inclusion in a Python triple-quoted docstring.
/// Escapes backslashes (which can escape the closing delimiter) and double
/// quotes (which would otherwise collide with adjacent triple-quote
/// delimiters).
fn sanitize_for_docstring(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Format ``text`` as a Python string literal, choosing single or
/// double quotes to minimise the number of escapes (matching
/// ``repr()``'s convention). Backslashes, newlines, and carriage
/// returns are always escaped; the quote character only gets escaped
/// when both forms appear in the input.
fn python_string_literal(text: &str) -> String {
    let escaped_common = text
        .replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace('\r', "\\r");
    let has_double = escaped_common.contains('"');
    let has_single = escaped_common.contains('\'');
    let (quote, body) = match (has_double, has_single) {
        (true, false) => ('\'', escaped_common),
        (false, _) | (true, true) => ('"', escaped_common.replace('"', "\\\"")),
    };
    format!("{quote}{body}{quote}")
}

/// Options for [`generate_files`].
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Config {
    /// Package name for the generated client
    pub package_name: String,
    /// Whether to generate async client
    pub generate_async: bool,
    /// Whether to generate sync client
    pub generate_sync: bool,
    /// Whether to generate testing utilities
    pub generate_testing: bool,
    /// Attempt to format generated code with ruff. Falls back to basic
    /// formatting when ruff is not installed, but fails if ruff is installed
    /// and returns an error.
    pub format: bool,
    /// Base URL for the API (optional)
    pub base_url: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            package_name: "api_client".to_string(),
            generate_async: true,
            generate_sync: true,
            generate_testing: false,
            format: true,
            base_url: None,
        }
    }
}

#[derive(Default)]
struct PythonMetadataUsage {
    stdlib_imports: BTreeSet<String>,
    runtime_imports: BTreeSet<String>,
    runtime_provided_types: BTreeSet<String>,
}

/// Resolve Python field optionality: determines whether a field needs a default
/// value of `None` and whether `| None` should be appended to its type hint.
///
/// Key presence comes from the shared wire-contract rules; this function only
/// maps the contract to Python rendering. Option-typed fields already carry
/// `| None` in their type hint via the type mapping, so `declared_nullable`
/// controls whether it must be appended for fields that may be absent.
fn resolve_field_optionality(
    facts: schema_codegen::FieldWireFacts<'_>,
    schema: &Schema,
    direction: schema_codegen::Direction,
    field_type: String,
) -> (bool, Option<String>, String, bool) {
    let contract = schema_codegen::resolve_field_wire_contract(facts, schema, direction);
    // A flattened field rendered as an ordinary field is present exactly when
    // its group is.
    let may_be_absent = matches!(
        contract.key,
        schema_codegen::KeyPresence::Optional
            | schema_codegen::KeyPresence::Flattened { optional: true }
    );
    let reject_null = may_be_absent && !contract.value_accepts_null;
    match (may_be_absent, contract.declared_nullable) {
        (true, true) => (true, Some("None".to_string()), field_type, reject_null),
        // None remains the omission default; generated field validators reject
        // explicit null for nonnullable fields without validating that default.
        (true, false) => (
            true,
            Some("None".to_string()),
            if top_level_alternatives(&field_type).contains(&"None") {
                // `None | None` doesn't evaluate: a unit type already is None.
                field_type
            } else {
                format!("{field_type} | None")
            },
            reject_null,
        ),
        (false, _) => (false, None, field_type, false),
    }
}

/// Whether a flattened field's group must be present. A flattened field has no
/// key, so its `required` flag doesn't apply; only an `Option` type makes the
/// group optional.
fn flattened_group_required(field: &reflectapi_schema::Field, schema: &Schema) -> bool {
    schema_codegen::resolve_field_wire_contract(
        schema_codegen::FieldWireFacts::of(field),
        schema,
        schema_codegen::Direction::Both,
    )
    .flattened_group_required()
}

/// Preserve omission separately from explicit null for omittable reflectapi
/// options. This describes the client's wire states, not the server default:
/// without `serde(default)`, Serde decodes a missing reflectapi option as None.
fn is_partial_field(field: &reflectapi_schema::Field) -> bool {
    !field.required && field.type_ref.name == "reflectapi::Option"
}

/// The `|`-separated members of an annotation, outside any brackets.
fn top_level_alternatives(annotation: &str) -> Vec<&str> {
    let annotation = annotation.trim();
    let mut depth = 0usize;
    let mut start = 0usize;
    let mut alternatives = Vec::new();
    for (index, character) in annotation.char_indices() {
        match character {
            '[' | '(' => depth += 1,
            ']' | ')' => depth = depth.saturating_sub(1),
            '|' if depth == 0 => {
                alternatives.push(annotation[start..index].trim());
                start = index + 1;
            }
            _ => {}
        }
    }
    alternatives.push(annotation[start..].trim());
    alternatives
}

struct PythonTypeMapping {
    type_hint: &'static str,
    imports: &'static [&'static str],
    runtime_imports: &'static [&'static str],
    provided_by_runtime: bool,
    ignore_type_arguments: bool,
}

impl PythonTypeMapping {
    const fn simple(type_hint: &'static str) -> Self {
        Self {
            type_hint,
            imports: &[],
            runtime_imports: &[],
            provided_by_runtime: false,
            ignore_type_arguments: false,
        }
    }
}

fn python_type_mappings() -> &'static HashMap<&'static str, PythonTypeMapping> {
    static MAPPINGS: LazyLock<HashMap<&'static str, PythonTypeMapping>> = LazyLock::new(|| {
        let mut m = HashMap::new();

        // Integer types
        for name in [
            "i8",
            "i16",
            "i32",
            "i64",
            "u8",
            "u16",
            "u32",
            "u64",
            "isize",
            "usize",
            "std::num::NonZeroU8",
            "std::num::NonZeroU16",
            "std::num::NonZeroU32",
            "std::num::NonZeroU64",
            "std::num::NonZeroU128",
        ] {
            m.insert(name, PythonTypeMapping::simple("int"));
        }

        // Float types
        m.insert("f32", PythonTypeMapping::simple("float"));
        m.insert("f64", PythonTypeMapping::simple("float"));

        // Bool
        m.insert("bool", PythonTypeMapping::simple("bool"));

        // String types
        for name in [
            "String",
            "std::string::String",
            "url::Url",
            "rust_decimal::Decimal",
            "chrono_tz::Tz",
        ] {
            m.insert(name, PythonTypeMapping::simple("str"));
        }

        // Collections
        m.insert("std::vec::Vec", PythonTypeMapping::simple("list[T]"));
        for name in [
            "std::collections::HashMap",
            "std::collections::BTreeMap",
            "indexmap::IndexMap",
        ] {
            m.insert(name, PythonTypeMapping::simple("dict[K, V]"));
        }

        // Option / Result
        m.insert("std::option::Option", PythonTypeMapping::simple("T | None"));
        m.insert("std::result::Result", PythonTypeMapping::simple("T | E"));

        // ReflectAPI runtime types
        // The three-state Option from reflectapi-schema renders as plain
        // `T | None`. The "absent on the wire" state is preserved at the
        // model level: classes with any `reflectapi::Option<_>` field
        // inherit from `ReflectapiPartialModel`, whose `@model_serializer`
        // drops fields not in `model_fields_set`.
        m.insert("reflectapi::Option", PythonTypeMapping::simple("T | None"));
        m.insert(
            "reflectapi::Empty",
            PythonTypeMapping {
                type_hint: "ReflectapiEmpty",
                imports: &[],
                runtime_imports: &["ReflectapiEmpty"],
                provided_by_runtime: true,
                ignore_type_arguments: false,
            },
        );
        m.insert(
            "reflectapi::Infallible",
            PythonTypeMapping {
                type_hint: "ReflectapiInfallible",
                imports: &[],
                runtime_imports: &["ReflectapiInfallible"],
                provided_by_runtime: true,
                ignore_type_arguments: false,
            },
        );

        // Date/time types. chrono writes nanoseconds, which Python's
        // `datetime` can't hold; `ReflectapiDateTime` is a `datetime` that
        // writes back the exact text it was read from (#243).
        for name in ["chrono::DateTime", "chrono::NaiveDateTime"] {
            m.insert(
                name,
                PythonTypeMapping {
                    type_hint: "ReflectapiDateTime",
                    imports: &[],
                    runtime_imports: &["ReflectapiDateTime"],
                    provided_by_runtime: true,
                    ignore_type_arguments: true,
                },
            );
        }
        m.insert(
            "chrono::NaiveDate",
            PythonTypeMapping {
                type_hint: "date",
                imports: &["from datetime import date"],
                runtime_imports: &[],
                provided_by_runtime: false,
                ignore_type_arguments: false,
            },
        );
        m.insert(
            "uuid::Uuid",
            PythonTypeMapping {
                type_hint: "UUID",
                imports: &["from uuid import UUID"],
                runtime_imports: &[],
                provided_by_runtime: false,
                ignore_type_arguments: false,
            },
        );
        m.insert(
            "std::time::Duration",
            PythonTypeMapping {
                // serde writes a Duration as `{"secs": <u64>, "nanos": <u32>}`,
                // which pydantic's `timedelta` doesn't read. The runtime's
                // `ReflectapiDuration` is a `timedelta` that reads that
                // shape and writes back the nanoseconds it was read with.
                type_hint: "ReflectapiDuration",
                imports: &[],
                runtime_imports: &["ReflectapiDuration"],
                provided_by_runtime: true,
                ignore_type_arguments: false,
            },
        );

        // Special types
        m.insert("std::tuple::Tuple0", PythonTypeMapping::simple("None"));
        // Rust tuples of arity >=1 serialise as JSON arrays of the same
        // arity. Pydantic's `tuple[A, B, …]` annotation validates that
        // exactly: a fixed-length heterogeneous sequence. Anything not
        // mapped here would otherwise render via
        // `type_name_to_python_ref` as `std.tuple.TupleN[A, B]`, which
        // is a dangling reference (there's no `std.tuple` submodule).
        // Cover up to Tuple16 — matches the arity ceiling enforced by
        // `reflectapi-schema` and Rust's own std trait impls.
        for arity in 1..=16 {
            let name: &'static str = match arity {
                1 => "std::tuple::Tuple1",
                2 => "std::tuple::Tuple2",
                3 => "std::tuple::Tuple3",
                4 => "std::tuple::Tuple4",
                5 => "std::tuple::Tuple5",
                6 => "std::tuple::Tuple6",
                7 => "std::tuple::Tuple7",
                8 => "std::tuple::Tuple8",
                9 => "std::tuple::Tuple9",
                10 => "std::tuple::Tuple10",
                11 => "std::tuple::Tuple11",
                12 => "std::tuple::Tuple12",
                13 => "std::tuple::Tuple13",
                14 => "std::tuple::Tuple14",
                15 => "std::tuple::Tuple15",
                16 => "std::tuple::Tuple16",
                _ => unreachable!(),
            };
            m.insert(name, PythonTypeMapping::simple("tuple"));
        }
        m.insert("serde_json::Value", PythonTypeMapping::simple("Any"));

        // Wrapper types (transparent)
        for name in ["std::boxed::Box", "std::sync::Arc", "std::rc::Rc"] {
            m.insert(name, PythonTypeMapping::simple("T"));
        }

        // Path types
        for name in ["std::path::PathBuf", "std::path::Path"] {
            m.insert(
                name,
                PythonTypeMapping {
                    type_hint: "Path",
                    imports: &["from pathlib import Path"],
                    runtime_imports: &[],
                    provided_by_runtime: false,
                    ignore_type_arguments: false,
                },
            );
        }

        // Network types
        m.insert(
            "std::net::IpAddr",
            PythonTypeMapping {
                type_hint: "IPv4Address | IPv6Address",
                imports: &["from ipaddress import IPv4Address, IPv6Address"],
                runtime_imports: &[],
                provided_by_runtime: false,
                ignore_type_arguments: false,
            },
        );
        m.insert(
            "std::net::Ipv4Addr",
            PythonTypeMapping {
                type_hint: "IPv4Address",
                imports: &["from ipaddress import IPv4Address"],
                runtime_imports: &[],
                provided_by_runtime: false,
                ignore_type_arguments: false,
            },
        );
        m.insert(
            "std::net::Ipv6Addr",
            PythonTypeMapping {
                type_hint: "IPv6Address",
                imports: &["from ipaddress import IPv6Address"],
                runtime_imports: &[],
                provided_by_runtime: false,
                ignore_type_arguments: false,
            },
        );

        m
    });
    &MAPPINGS
}

fn collect_python_metadata_usage(all_type_names: &[String]) -> PythonMetadataUsage {
    let mut usage = PythonMetadataUsage::default();
    let mappings = python_type_mappings();

    for type_name in all_type_names {
        let Some(mapping) = mappings.get(type_name.as_str()) else {
            continue;
        };

        for import in mapping.imports {
            usage.stdlib_imports.insert((*import).to_string());
        }
        for import in mapping.runtime_imports {
            usage.runtime_imports.insert((*import).to_string());
        }
        if mapping.provided_by_runtime {
            usage.runtime_provided_types.insert(type_name.clone());
        }
    }

    usage
}

/// Generate optimized imports with proper sorting and deduplication
fn generate_optimized_imports(imports: &templates::Imports) -> String {
    let mut stdlib_imports = BTreeSet::new();
    let mut typing_imports = BTreeSet::new();
    let mut third_party_imports = BTreeSet::new();
    let mut runtime_imports: BTreeSet<String> = BTreeSet::new();

    // Standard library - enum
    if imports.has_enums {
        stdlib_imports.insert("from enum import Enum".to_string());
    }

    // Standard library - warnings
    if imports.has_warnings {
        stdlib_imports.insert("import warnings".to_string());
    }

    stdlib_imports.extend(imports.extra_stdlib_imports.iter().cloned());

    // Streaming methods return the runtime's stream wrappers.
    if imports.has_streaming {
        if imports.has_sync {
            runtime_imports.insert("ApiStream".to_string());
        }
        if imports.has_async {
            runtime_imports.insert("AsyncApiStream".to_string());
        }
    }

    // Typing imports - always include base ones
    typing_imports.insert("Any");
    typing_imports.insert("Optional");
    if imports.has_generics || !imports.global_type_vars.is_empty() {
        typing_imports.insert("TypeVar");
        typing_imports.insert("Generic");
    }
    typing_imports.insert("Union");

    if imports.has_annotated {
        typing_imports.insert("Annotated");
    }
    if imports.has_literal {
        typing_imports.insert("Literal");
    }
    if imports.has_new_types {
        typing_imports.insert("NewType");
    }

    // Pydantic imports — Field is always imported since it's used for
    // descriptions, aliases, discriminators, and defaults across many contexts.
    third_party_imports.insert("BaseModel");
    third_party_imports.insert("ConfigDict");
    third_party_imports.insert("Field");
    if imports.has_discriminated_unions || imports.has_tuple_structs {
        third_party_imports.insert("RootModel");
    }
    if imports.has_externally_tagged_enums {
        third_party_imports.insert("RootModel");
        third_party_imports.insert("model_validator");
        third_party_imports.insert("model_serializer");
        runtime_imports.insert(
            "externally_tagged_json_schema as _externally_tagged_json_schema, parse_externally_tagged as _parse_externally_tagged, serialize_externally_tagged as _serialize_externally_tagged".to_string(),
        );
    }
    if imports.has_forward_compatible_enums {
        third_party_imports.insert("model_validator");
        third_party_imports.insert("RootModel");
        runtime_imports
            .insert("UnknownEnumValue, classify_tagged_enum as _classify_tagged_enum, known_variants_json_schema as _known_variants_json_schema".to_string());
    }
    if imports.has_typed_flattened_enum {
        third_party_imports.insert("model_serializer");
        third_party_imports.insert("model_validator");
        runtime_imports
            .insert("flattened_enum_json_schema as _flattened_enum_json_schema".to_string());
    }
    if imports.has_field_validators {
        third_party_imports.insert("field_validator");
    }
    if imports.has_model_validators {
        third_party_imports.insert("model_validator");
    }

    // Runtime imports - client bases
    if imports.has_async && imports.has_sync {
        runtime_imports.insert("AsyncClientBase, ClientBase, ApiResponse".to_string());
    } else if imports.has_async {
        runtime_imports.insert("AsyncClientBase, ApiResponse".to_string());
    } else if imports.has_sync {
        runtime_imports.insert("ClientBase, ApiResponse".to_string());
    }

    if imports.has_partial_models {
        runtime_imports.insert("ReflectapiPartialModel".to_string());
    }

    runtime_imports.extend(imports.extra_runtime_imports.iter().cloned());

    // Build the final import string
    let mut result = Vec::new();

    // Add header
    result.push("# Standard library imports".to_string());
    let mut merged_from_imports: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut plain_stdlib_imports = Vec::new();
    for import in stdlib_imports {
        if let Some(rest) = import.strip_prefix("from ") {
            if let Some((module, names)) = rest.split_once(" import ") {
                let entry = merged_from_imports.entry(module.to_string()).or_default();
                for name in names.split(", ") {
                    entry.insert(name.to_string());
                }
                continue;
            }
        }
        plain_stdlib_imports.push(import);
    }
    for import in plain_stdlib_imports {
        result.push(import);
    }
    for (module, names) in merged_from_imports {
        let mut names = names.into_iter().collect::<Vec<_>>();
        if module == "datetime" {
            let rank = |name: &str| match name {
                "datetime" => 0,
                "date" => 1,
                "timedelta" => 2,
                _ => 99,
            };
            names.sort_by_key(|name| (rank(name), name.clone()));
        }
        result.push(format!("from {module} import {}", names.join(", ")));
    }

    // Add typing imports
    if !typing_imports.is_empty() {
        let typing_list: Vec<&str> = typing_imports.iter().copied().collect();
        result.push(format!("from typing import {}", typing_list.join(", ")));
    }

    result.push("".to_string());
    result.push("# Third-party imports".to_string());

    // Add pydantic imports
    if !third_party_imports.is_empty() {
        let pydantic_list: Vec<&str> = third_party_imports.iter().copied().collect();
        result.push(format!("from pydantic import {}", pydantic_list.join(", ")));
    }

    // `typing_extensions.deprecated` (PEP 702) on deprecated methods; imported
    // as a module so a generated method named `deprecated` can't shadow it.
    if imports.has_warnings {
        result.push("import typing_extensions".to_string());
    }

    result.push("".to_string());
    result.push("# Runtime imports".to_string());

    // Add runtime imports
    for import in runtime_imports {
        result.push(format!("from reflectapi_runtime import {import}"));
    }

    // Add testing imports
    if imports.has_testing {
        result.push(
            "from reflectapi_runtime.testing import MockClient, create_api_response".to_string(),
        );
    }

    result.push("".to_string());
    result.join("\n")
}

/// Topologically sort types to ensure dependencies are defined before dependents.
///
/// Uses Kahn's algorithm to resolve type dependencies and prevent forward reference errors.
/// For example, if type A references type B, then B will appear before A in the output.
///
/// # Arguments
/// * `type_names` - List of type names to sort
/// * `schema` - Schema containing type definitions and their dependencies
///
/// Collect all TypeVars used by a type.
fn collect_type_vars_from_type(
    type_def: &Type,
    schema: &Schema,
    implemented_types: &BTreeMap<String, String>,
    used_type_vars: &mut BTreeSet<String>,
) -> anyhow::Result<()> {
    match type_def {
        Type::Struct(struct_def) => {
            // Collect active generic parameter names for this struct
            let generic_params: Vec<String> = infer_struct_generic_params(struct_def, schema);

            // Track used generic type variables
            for generic in &generic_params {
                used_type_vars.insert(generic.clone());
            }

            // Process fields to collect TypeVars from field types
            for field in struct_def.fields.iter() {
                collect_type_vars_from_type_ref(
                    &field.type_ref,
                    schema,
                    implemented_types,
                    &generic_params,
                    used_type_vars,
                )?;
            }
        }
        Type::Enum(enum_def) => {
            // Collect active generic parameter names for this enum
            let generic_params: Vec<String> = infer_enum_generic_params(enum_def, schema);

            // Track used generic type variables
            for generic in &generic_params {
                used_type_vars.insert(generic.clone());
            }

            // Process variants to collect TypeVars
            for variant in &enum_def.variants {
                match &variant.fields {
                    reflectapi_schema::Fields::Named(fields) => {
                        for field in fields {
                            collect_type_vars_from_type_ref(
                                &field.type_ref,
                                schema,
                                implemented_types,
                                &generic_params,
                                used_type_vars,
                            )?;
                        }
                    }
                    reflectapi_schema::Fields::Unnamed(fields) => {
                        for field in fields {
                            collect_type_vars_from_type_ref(
                                &field.type_ref,
                                schema,
                                implemented_types,
                                &generic_params,
                                used_type_vars,
                            )?;
                        }
                    }
                    reflectapi_schema::Fields::None => {}
                }
            }
        }
        Type::Primitive(_) => {}
    }
    Ok(())
}

/// Collect TypeVars from a type reference
fn collect_type_vars_from_type_ref(
    type_ref: &TypeReference,
    _schema: &Schema,
    _implemented_types: &BTreeMap<String, String>,
    active_generics: &[String],
    used_type_vars: &mut BTreeSet<String>,
) -> anyhow::Result<()> {
    // Check if this is an active generic parameter
    if active_generics.contains(&type_ref.name) {
        used_type_vars.insert(type_ref.name.clone());
    }

    // Process generic arguments
    for arg in type_ref.type_arguments() {
        collect_type_vars_from_type_ref(
            arg,
            _schema,
            _implemented_types,
            active_generics,
            used_type_vars,
        )?;
    }

    Ok(())
}

/// Helper function to collect generic type variables from a type reference
fn collect_generic_type_vars(
    type_ref: &TypeReference,
    out: &mut std::collections::HashSet<String>,
) {
    // This is similar to the visit_typevars function in the enum logic
    if type_ref.arguments.is_empty() && is_probable_typevar(&type_ref.name) {
        out.insert(type_ref.name.clone());
    }
    for arg in type_ref.type_arguments() {
        collect_generic_type_vars(arg, out);
    }
}

/// Render a struct that contains flattened fields using direct field expansion.
///
/// For flattened structs, fields are expanded inline into the parent model.
/// For flattened internally-tagged enums, we generate per-variant models that
/// merge the parent's fields with each variant's fields + the tag discriminator,
/// then emit a discriminated union RootModel. This matches the wire format that
/// serde produces with `#[serde(flatten)]` on internally-tagged enums.
fn render_struct_with_flatten(
    struct_def: &reflectapi_schema::Struct,
    schema: &Schema,
    implemented_types: &BTreeMap<String, String>,
    class_names: &BTreeMap<String, String>,
    used_type_vars: &mut BTreeSet<String>,
) -> anyhow::Result<String> {
    let unwrapped = unwrap_flattened_wrappers(struct_def, schema);
    let struct_def = unwrapped.as_ref().unwrap_or(struct_def);
    // Materializing loses the group structure, so it's read beforehand.
    let flattened_groups = optional_flattened_groups(struct_def.fields.iter(), schema);
    let effective = materialize_nested_policy_flatten(struct_def, schema)?;
    let struct_def = effective.as_ref().unwrap_or(struct_def);
    let struct_name = python_class_name(&struct_def.name, class_names);
    let active_generics: Vec<String> = struct_def
        .parameters
        .iter()
        .map(|p| p.name.clone())
        .collect();

    for generic in &active_generics {
        used_type_vars.insert(generic.clone());
    }

    // Forward-compatible tagged enums need a typed field so their classifier
    // can distinguish unfamiliar tags from malformed known variants.
    let flattened_tagged_enum =
        struct_def
            .fields
            .iter()
            .filter(|f| f.flattened())
            .find_map(|field| {
                let type_name = resolve_flattened_type_name(&field.type_ref);
                match schema.get_type(type_name) {
                    Some(reflectapi_schema::Type::Enum(enum_def)) => {
                        match &enum_def.representation {
                            reflectapi_schema::Representation::Internal { tag } => {
                                Some((field, enum_def.clone(), tag.clone()))
                            }
                            reflectapi_schema::Representation::Adjacent { tag, .. }
                                if enum_def.open || enum_def.variants.iter().any(|v| v.other) =>
                            {
                                Some((field, enum_def.clone(), tag.clone()))
                            }
                            reflectapi_schema::Representation::External if !enum_def.open => {
                                Some((field, enum_def.clone(), String::new()))
                            }
                            _ => None,
                        }
                    }
                    _ => None,
                }
            });

    if let Some((enum_field, enum_def, tag)) = flattened_tagged_enum {
        render_struct_with_flattened_tagged_enum(
            struct_def,
            &struct_name,
            &enum_def,
            enum_field,
            &tag,
            schema,
            implemented_types,
            class_names,
            &active_generics,
            &flattened_groups,
            used_type_vars,
        )
    } else {
        // Standard path: expand all flattened fields inline
        render_struct_with_flatten_standard(
            struct_def,
            &struct_name,
            schema,
            implemented_types,
            class_names,
            &active_generics,
            flattened_groups,
            used_type_vars,
        )
    }
}

/// Expand nested flattened structs only when one contains a response enum
/// whose tag must be classified before Pydantic validates it. Keep the enum
/// field marked as flattened so the existing tagged-enum renderer handles it.
fn materialize_nested_policy_flatten(
    struct_def: &reflectapi_schema::Struct,
    schema: &Schema,
) -> anyhow::Result<Option<reflectapi_schema::Struct>> {
    fn expand(
        fields: &reflectapi_schema::Fields,
        schema: &Schema,
        depth: usize,
        required: bool,
        policy_count: &mut usize,
        nested_policy: &mut bool,
    ) -> Vec<reflectapi_schema::Field> {
        let mut expanded = Vec::new();
        for field in fields.iter() {
            if field.flattened() && depth < 10 {
                let type_name = resolve_flattened_type_name(&field.type_ref);
                if let Some(Type::Struct(inner)) = schema.get_type(type_name) {
                    expanded.extend(expand(
                        &inner.fields,
                        schema,
                        depth + 1,
                        required && flattened_group_required(field, schema),
                        policy_count,
                        nested_policy,
                    ));
                    continue;
                }
                if let Some(Type::Enum(enum_def)) = schema.get_type(type_name) {
                    if (enum_def.open || enum_def.variants.iter().any(|v| v.other))
                        && matches!(
                            enum_def.representation,
                            reflectapi_schema::Representation::Internal { .. }
                                | reflectapi_schema::Representation::Adjacent { .. }
                        )
                    {
                        *policy_count += 1;
                        *nested_policy |= depth > 0;
                    }
                }
            }
            let mut cloned = field.clone();
            cloned.required &= required;
            expanded.push(cloned);
        }
        expanded
    }

    let mut policy_count = 0;
    let mut nested_policy = false;
    let fields = expand(
        &struct_def.fields,
        schema,
        0,
        true,
        &mut policy_count,
        &mut nested_policy,
    );
    if !nested_policy {
        return Ok(None);
    }
    anyhow::ensure!(
        policy_count == 1,
        "python codegen: nested flattened response enums require exactly one open or fallback enum"
    );
    let mut effective = struct_def.clone();
    effective.fields = reflectapi_schema::Fields::Named(fields);
    Ok(Some(effective))
}

/// The optional flattened groups among `fields`, including those nested in
/// other flattened structs, as the model fields each contributes.
fn optional_flattened_groups<'a>(
    fields: impl IntoIterator<Item = &'a reflectapi_schema::Field>,
    schema: &'a Schema,
) -> Vec<templates::FlattenedGroup> {
    let lookup = |name: &str| schema.get_type(name);
    let names = |fields: Vec<&reflectapi_schema::Field>| {
        fields
            .into_iter()
            .map(|field| sanitize_field_name_with_alias(field.name(), field.serde_name()).0)
            .collect::<Vec<_>>()
    };
    let mut groups = Vec::new();
    for field in fields.into_iter().filter(|field| field.flattened()) {
        let group = schema_codegen::FlattenedGroup::of(field, &lookup);
        let schema_codegen::Layout::Struct(layout) = &group.layout else {
            continue;
        };
        let nested = layout.optional_struct_groups();
        let optional = group.optional.then_some(layout);
        for layout in optional.into_iter().chain(nested) {
            // A group whose fields aren't all known can't be checked.
            if let Some(fields) = layout.all_fields() {
                groups.push(templates::FlattenedGroup {
                    fields: names(fields),
                    required: names(layout.required_fields()),
                });
            }
        }
    }
    groups
}

/// The optional flattened groups of a variant's fields, or of the struct a
/// newtype variant wraps.
fn variant_flattened_groups<'a>(
    variant: &'a reflectapi_schema::Variant,
    schema: &'a Schema,
) -> Vec<templates::FlattenedGroup> {
    match schema_codegen::Shape::of(&variant.fields) {
        schema_codegen::Shape::Newtype(newtype) => {
            match schema.get_type(resolve_flattened_type_name(&newtype.type_ref)) {
                Some(Type::Struct(inner)) => optional_flattened_groups(inner.fields.iter(), schema),
                _ => Vec::new(),
            }
        }
        schema_codegen::Shape::Tuple(_) => Vec::new(),
        schema_codegen::Shape::Unit | schema_codegen::Shape::Struct(_) => {
            optional_flattened_groups(variant.fields.iter(), schema)
        }
    }
}

/// Resolve the target type name for a flattened field, unwrapping `Option<T>`
/// `struct_def` with each flattened field that names a newtype or transparent
/// struct naming the type it wraps instead, or `None` if no field does.
///
/// Serde writes a flattened wrapper exactly as the type it wraps, so the
/// renderers, which decide a flattened field's handling from the type it
/// names, would otherwise miss an enum behind one.
fn unwrap_flattened_wrappers(
    struct_def: &reflectapi_schema::Struct,
    schema: &Schema,
) -> Option<reflectapi_schema::Struct> {
    let mut unwrapped = struct_def.clone();
    let mut changed = false;
    for field in unwrapped.fields.iter_mut().filter(|f| f.flattened()) {
        let is_option = (field.type_ref.name == "std::option::Option"
            || field.type_ref.name == "reflectapi::Option")
            && matches!(field.type_ref.arguments.as_slice(), [TypeArgument::Type(_)]);
        let target = if is_option {
            field.type_ref.arguments[0].as_type_mut().unwrap()
        } else {
            &mut field.type_ref
        };
        // Bounded, as a schema can describe a wrapper of itself.
        for _ in 0..10 {
            let Some(Type::Struct(wrapper)) = schema.get_type(&target.name) else {
                break;
            };
            // A generic wrapper's field names its parameter, not a type.
            if !wrapper.parameters.is_empty() {
                break;
            }
            let Some(inner) = schema_codegen::wrapped_field(wrapper) else {
                break;
            };
            *target = inner.type_ref.clone();
            changed = true;
        }
    }
    changed.then_some(unwrapped)
}

fn resolve_flattened_type_name(type_ref: &TypeReference) -> &str {
    match type_ref.type_argument(0) {
        Some(inner)
            if type_ref.name == "std::option::Option" || type_ref.name == "reflectapi::Option" =>
        {
            &inner.name
        }
        _ => &type_ref.name,
    }
}

/// Render a struct with a flattened tagged enum. Forward-compatible response
/// enums keep a typed field; legacy closed internal enums use merged variants.
#[allow(clippy::too_many_arguments)]
fn render_struct_with_flattened_tagged_enum(
    struct_def: &reflectapi_schema::Struct,
    struct_name: &str,
    enum_def: &reflectapi_schema::Enum,
    enum_field: &reflectapi_schema::Field,
    tag: &str,
    schema: &Schema,
    implemented_types: &BTreeMap<String, String>,
    class_names: &BTreeMap<String, String>,
    active_generics: &[String],
    flattened_groups: &[templates::FlattenedGroup],
    used_type_vars: &mut BTreeSet<String>,
) -> anyhow::Result<String> {
    let direction = schema_codegen::Direction::of(schema, &struct_def.name);
    let mut output = String::new();
    let mut union_variant_names: Vec<String> = Vec::new();

    // Collect the parent struct's non-flattened fields + any flattened struct fields
    let mut base_fields: Vec<templates::Field> = Vec::new();
    for field in struct_def.fields.iter().filter(|f| !f.flattened()) {
        let (python_name, alias) = sanitize_field_name_with_alias(field.name(), field.serde_name());
        let field_type = type_ref_to_python_type(
            &field.type_ref,
            schema,
            implemented_types,
            class_names,
            active_generics,
            used_type_vars,
        )?;
        let (optional, default_value, final_type, reject_null) = resolve_field_optionality(
            schema_codegen::FieldWireFacts::of(field),
            schema,
            direction,
            field_type,
        );
        base_fields.push(templates::Field {
            name: python_name,
            type_annotation: final_type,
            description: Some(field.description().to_string()),
            deprecation_note: field.deprecation().map(|d| d.message()),
            optional,
            default_value,
            alias,

            is_partial: is_partial_field(field),

            reject_null,
        });
    }

    // Also expand any flattened struct fields (non-enum) into base_fields
    for field in struct_def.fields.iter().filter(|f| f.flattened()) {
        let type_name = resolve_flattened_type_name(&field.type_ref);
        if let Some(reflectapi_schema::Type::Struct(_)) = schema.get_type(type_name) {
            let flattened = collect_flattened_fields(
                field,
                schema,
                direction,
                implemented_types,
                class_names,
                active_generics,
                used_type_vars,
            )?;
            base_fields.extend(flattened);
        // The selected enum is rendered below; other enum fields remain typed.
        } else if let Some(reflectapi_schema::Type::Enum(flattened_enum_def)) =
            schema.get_type(type_name)
        {
            // Preserve legacy handling of internal enums while also recognizing
            // the selected adjacent enum.
            let is_the_expanding_enum = matches!(
                &flattened_enum_def.representation,
                reflectapi_schema::Representation::Internal { .. }
            ) || flattened_enum_def.name == enum_def.name;
            if !is_the_expanding_enum {
                let field_type = type_ref_to_python_type(
                    &field.type_ref,
                    schema,
                    implemented_types,
                    class_names,
                    active_generics,
                    used_type_vars,
                )?;
                let (python_name, alias) =
                    sanitize_field_name_with_alias(field.name(), field.serde_name());
                let (optional, default_value, final_type, reject_null) = resolve_field_optionality(
                    schema_codegen::FieldWireFacts::of(field),
                    schema,
                    direction,
                    field_type,
                );
                base_fields.push(templates::Field {
                    name: python_name,
                    type_annotation: final_type,
                    description: Some(field.description().to_string()),
                    deprecation_note: field.deprecation().map(|d| d.message()),
                    optional,
                    default_value,
                    alias,

                    is_partial: is_partial_field(field),

                    reject_null,
                });
            }
        }
    }

    if enum_def.open
        || enum_def.variants.iter().any(|v| v.other)
        || matches!(
            enum_def.representation,
            reflectapi_schema::Representation::External
        )
    {
        let mut enum_type = type_ref_to_python_type(
            &enum_field.type_ref,
            schema,
            implemented_types,
            class_names,
            active_generics,
            used_type_vars,
        )?;
        let enum_class = python_class_name(&enum_def.name, class_names);
        let enum_module = enum_def.name.rsplit_once("::").map(|(module, _)| module);
        let struct_module = struct_def.name.rsplit_once("::").map(|(module, _)| module);
        if let (Some(enum_module), Some(struct_module)) = (enum_module, struct_module) {
            if enum_module == struct_module
                || struct_module.starts_with(&format!("{enum_module}::"))
            {
                // A child namespace can import a class already defined in its
                // parent. This gives static checkers a concrete type instead of
                // a dynamically attached namespace attribute (which is `Any`).
                if enum_module != struct_module {
                    let levels = struct_module[enum_module.len() + 2..].split("::").count();
                    output.push_str(&format!(
                        "from {} import {}\n\n",
                        ".".repeat(levels + 1),
                        enum_class
                    ));
                }
                enum_type = enum_type.replacen(
                    &type_name_to_python_ref(&enum_def.name, class_names),
                    &enum_class,
                    1,
                );
            }
        }
        let (enum_field_name, _) =
            sanitize_field_name_with_alias(enum_field.name(), enum_field.name());
        let (enum_optional, enum_default, enum_type, enum_reject_null) = resolve_field_optionality(
            schema_codegen::FieldWireFacts::of(enum_field),
            schema,
            direction,
            enum_type,
        );
        let enum_class_check = if enum_type.starts_with(&enum_class) {
            enum_class
        } else {
            type_name_to_python_ref(&enum_def.name, class_names)
        };
        let mut fields = base_fields.clone();
        fields.push(templates::Field {
            name: enum_field_name.clone(),
            type_annotation: enum_type,
            description: Some(enum_field.description().to_string()),
            deprecation_note: enum_field.deprecation().map(|d| d.message()),
            optional: enum_optional,
            default_value: enum_default,
            alias: None,
            is_partial: is_partial_field(enum_field),
            reject_null: enum_reject_null,
        });
        let parent_keys = base_fields
            .iter()
            .map(|field| python_string_literal(field.alias.as_deref().unwrap_or(&field.name)))
            .collect::<Vec<_>>();
        let parent_keys = if parent_keys.is_empty() {
            "frozenset()".to_string()
        } else {
            format!("frozenset(({},))", parent_keys.join(", "))
        };
        let class = templates::DataClass {
            name: struct_name.to_string(),
            description: Some(struct_def.description().to_string()),
            fields,
            is_tuple: false,
            is_generic: !active_generics.is_empty(),
            generic_params: active_generics.to_vec(),
            flattened_groups: flattened_groups.to_vec(),
        }
        .render();
        output.push_str(class.trim_end());
        let missing_tag = if enum_optional {
            "            return {key: value for key, value in data.items() if key in parent_keys}\n"
        } else {
            "            raise ValueError('Flattened enum requires a top-level discriminator')\n"
        };
        let typed_none = if enum_optional {
            format!(
                " or data[{}] is None",
                python_string_literal(&enum_field_name)
            )
        } else {
            String::new()
        };
        // Serde's flattened internal map accepts numeric variant identifiers
        // for a declared `other` unit fallback. Reproduce that local wire rule
        // without widening ordinary tagged enums or open enum classifiers.
        let numeric_fallback = if matches!(
            enum_def.representation,
            reflectapi_schema::Representation::Internal { .. }
        ) {
            enum_def.variants.iter().find(|variant| variant.other).map(|other| {
                let tags = enum_def
                    .variants
                    .iter()
                    .map(|variant| python_string_literal(variant.serde_name()))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!(
                    "        discriminator = parent[{field}].get({tag})\n        if isinstance(discriminator, int) and not isinstance(discriminator, bool) and 0 <= discriminator <= 18446744073709551615:\n            tags = ({tags},)\n            parent[{field}][{tag}] = tags[discriminator] if discriminator < len(tags) else {fallback}\n",
                    field = python_string_literal(&enum_field_name),
                    tag = python_string_literal(tag),
                    fallback = python_string_literal(other.serde_name()),
                )
            }).unwrap_or_default()
        } else {
            String::new()
        };
        let field = python_string_literal(&enum_field_name);
        let presence_keys = match &enum_def.representation {
            reflectapi_schema::Representation::External => enum_tag_tuple(enum_def),
            _ => format!("({},)", python_string_literal(tag)),
        };
        let optional_schema_arg = if enum_optional { ", optional=True" } else { "" };
        // A flattened unit variant of an externally tagged enum is a key
        // with a null value, as serde writes it.
        let unit_variant = if matches!(
            enum_def.representation,
            reflectapi_schema::Representation::External
        ) {
            "        if isinstance(enum_value, str):\n            enum_value = {enum_value: None}\n"
        } else {
            ""
        };
        let unflatten = if matches!(
            enum_def.representation,
            reflectapi_schema::Representation::External
        ) {
            let missing_variant = if enum_optional {
                "            return {key: value for key, value in data.items() if key in parent_keys}\n"
            } else {
                "            raise ValueError('Flattened enum requires a variant key')\n"
            };
            // An enum of unit variants only is a string enum, which takes the
            // tag itself; serde writes its flattened variant as `"Tag": null`.
            let variant_value = if enum_def.variants.iter().all(|v| {
                matches!(
                    schema_codegen::Shape::of(&v.fields),
                    schema_codegen::Shape::Unit
                )
            }) {
                "key if data[key] is None else {key: data[key]}"
            } else {
                "{key: data[key]}"
            };
            format!(
                "        variant_keys = {}\n        present = variant_keys.intersection(data)\n        if len(present) != 1:\n            if not present and {field} in data:\n                if isinstance(data[{field}], {enum_class_check}){typed_none}:\n                    return data\n                raise ValueError('Flattened enum requires a variant key')\n            if present:\n                raise ValueError('Flattened enum requires exactly one variant key')\n{missing_variant}        parent = {{key: value for key, value in data.items() if key in parent_keys}}\n        key = next(iter(present))\n        parent[{field}] = {variant_value}\n",
                enum_tag_set(enum_def),
            )
        } else {
            let tag = python_string_literal(tag);
            format!(
                "        if {tag} not in data:\n            if {field} in data:\n                if isinstance(data[{field}], {enum_class_check}){typed_none}:\n                    return data\n                raise ValueError('Flattened enum requires a top-level discriminator')\n{missing_tag}        parent = {{key: value for key, value in data.items() if key in parent_keys}}\n        parent[{field}] = {{key: value for key, value in data.items() if key not in parent_keys}}\n{numeric_fallback}"
            )
        };
        output.push_str(&format!(
            "\n\n    @model_validator(mode='before')\n    @classmethod\n    def _unflatten_enum(cls, data):\n        if not isinstance(data, dict):\n            return data\n        parent_keys = {parent_keys}\n{unflatten}        return parent\n\n    @model_serializer(mode='wrap')\n    def _flatten_enum(self, handler):\n        value = handler(self)\n        enum_value = value.pop({field}, None)\n        if enum_value is None:\n            return value\n{unit_variant}        return {{**value, **enum_value}}\n\n    @classmethod\n    def __get_pydantic_json_schema__(cls, core_schema, handler):\n        return _flattened_enum_json_schema(core_schema, handler, {field}, {presence_keys}{optional_schema_arg})\n\n",
        ));
        return Ok(output);
    }

    // Generate per-variant models
    for variant in &enum_def.variants {
        let variant_class_name = format!("{}{}", struct_name, to_pascal_case(variant.name()));
        union_variant_names.push(variant_class_name.clone());

        // Start with base fields from the parent struct
        let mut fields = base_fields.clone();

        // Add the tag discriminator field
        let (sanitized_tag, tag_alias) = sanitize_field_name_with_alias(tag, tag);
        fields.push(templates::Field {
            name: sanitized_tag.clone(),
            type_annotation: format!("Literal['{}']", variant.serde_name()),
            description: Some("Discriminator field".to_string()),
            deprecation_note: None,
            optional: false,
            default_value: Some(format!("\"{}\"", variant.serde_name())),
            alias: tag_alias.clone(),

            is_partial: false,

            reject_null: false,
        });

        // Add variant-specific fields
        match schema_codegen::Shape::of(&variant.fields) {
            schema_codegen::Shape::Struct(named_fields) => {
                for vf in named_fields {
                    let field_type = type_ref_to_python_type(
                        &vf.type_ref,
                        schema,
                        implemented_types,
                        class_names,
                        active_generics,
                        used_type_vars,
                    )?;
                    let (optional, default_value, final_type, reject_null) =
                        resolve_field_optionality(
                            schema_codegen::FieldWireFacts::of(vf),
                            schema,
                            direction,
                            field_type,
                        );
                    let (sanitized, alias) =
                        sanitize_field_name_with_alias(vf.name(), vf.serde_name());
                    fields.push(templates::Field {
                        name: sanitized,
                        type_annotation: final_type,
                        description: Some(vf.description().to_string()),
                        deprecation_note: vf.deprecation().map(|d| d.message()),
                        optional,
                        default_value,
                        alias,

                        is_partial: is_partial_field(vf),

                        reject_null,
                    });
                }
            }
            schema_codegen::Shape::Newtype(inner) => {
                // Tuple variant with one field — expand inner struct fields
                let inner_name = if inner.type_ref.name == "std::boxed::Box" {
                    inner
                        .type_ref
                        .type_argument(0)
                        .map(|a| a.name.as_str())
                        .unwrap_or(&inner.type_ref.name)
                } else {
                    &inner.type_ref.name
                };
                if let Some(reflectapi_schema::Type::Struct(inner_struct)) =
                    schema.get_type(inner_name)
                {
                    for sf in inner_struct.fields.iter() {
                        if sf.flattened() {
                            // The inner struct has its own flatten — expand
                            // those fields inline so the wire shape is
                            // preserved across the tuple-variant boundary.
                            let nested = collect_flattened_fields(
                                sf,
                                schema,
                                direction,
                                implemented_types,
                                class_names,
                                active_generics,
                                used_type_vars,
                            )?;
                            fields.extend(nested);
                            continue;
                        }
                        let field_type = type_ref_to_python_type(
                            &sf.type_ref,
                            schema,
                            implemented_types,
                            class_names,
                            active_generics,
                            used_type_vars,
                        )?;
                        let (sanitized, alias) =
                            sanitize_field_name_with_alias(sf.name(), sf.serde_name());
                        let (optional, default_value, final_type, reject_null) =
                            resolve_field_optionality(
                                schema_codegen::FieldWireFacts::of(sf),
                                schema,
                                direction,
                                field_type,
                            );
                        fields.push(templates::Field {
                            name: sanitized,
                            type_annotation: final_type,
                            description: Some(sf.description().to_string()),
                            deprecation_note: sf.deprecation().map(|d| d.message()),
                            optional,
                            default_value,
                            alias,

                            is_partial: is_partial_field(sf),

                            reject_null,
                        });
                    }
                }
            }
            schema_codegen::Shape::Unit => {
                // Unit variant — no additional fields beyond tag
            }
            schema_codegen::Shape::Tuple(_) => {
                // Multi-field tuple variant — not supported for flattening
            }
        }

        // Render the variant class
        let variant_template = templates::DataClass {
            name: variant_class_name,
            description: Some(format!("'{}' variant of {}", variant.name(), struct_name)),
            fields,
            is_tuple: false,
            is_generic: !active_generics.is_empty(),
            generic_params: active_generics.to_vec(),
            flattened_groups: flattened_groups
                .iter()
                .cloned()
                .chain(variant_flattened_groups(variant, schema))
                .collect(),
        };
        output.push_str(&variant_template.render());
        output.push('\n');
    }

    // Handle empty enum (no variants)
    if union_variant_names.is_empty() {
        output.push_str(&format!(
            "\nclass {struct_name}(RootModel):\n    \"\"\"Empty discriminated union (no variants)\"\"\"\n    root: None = None\n"
        ));
        return Ok(output);
    }

    // Render the parent type as a discriminated union RootModel
    let (sanitized_tag, _) = sanitize_field_name_with_alias(tag, tag);
    let union_type = union_variant_names.join(",\n            ");
    output.push_str(&format!(
        "\nclass {struct_name}(RootModel):\n    root: Annotated[\n        Union[\n            {union_type},\n        ],\n        Field(discriminator=\"{sanitized_tag}\"),\n    ]\n"
    ));

    // Note: model_rebuild() for per-variant classes is handled by the global
    // rebuild section after namespace classes are defined. Inline rebuild here
    // would fail because dotted namespace references (used in type annotations)
    // cannot be resolved until namespace classes exist.

    Ok(output)
}

/// Standard flatten path: expand all flattened struct fields inline into a single model.
#[allow(clippy::too_many_arguments)]
fn render_struct_with_flatten_standard(
    struct_def: &reflectapi_schema::Struct,
    struct_name: &str,
    schema: &Schema,
    implemented_types: &BTreeMap<String, String>,
    class_names: &BTreeMap<String, String>,
    active_generics: &[String],
    flattened_groups: Vec<templates::FlattenedGroup>,
    used_type_vars: &mut BTreeSet<String>,
) -> anyhow::Result<String> {
    let direction = schema_codegen::Direction::of(schema, &struct_def.name);
    let mut all_fields = Vec::new();

    // Add regular fields
    for field in struct_def.fields.iter().filter(|f| !f.flattened()) {
        let (python_name, alias) = sanitize_field_name_with_alias(field.name(), field.serde_name());
        let field_type = type_ref_to_python_type(
            &field.type_ref,
            schema,
            implemented_types,
            class_names,
            active_generics,
            used_type_vars,
        )?;

        let (optional, default_value, final_type, reject_null) = resolve_field_optionality(
            schema_codegen::FieldWireFacts::of(field),
            schema,
            direction,
            field_type,
        );
        all_fields.push(templates::Field {
            name: python_name,
            type_annotation: final_type,
            description: Some(field.description().to_string()),
            deprecation_note: field.deprecation().map(|d| d.message()),
            optional,
            default_value,
            alias,

            is_partial: is_partial_field(field),

            reject_null,
        });
    }

    // Add flattened fields (expanded directly)
    for field in struct_def.fields.iter().filter(|f| f.flattened()) {
        let flattened_fields = collect_flattened_fields(
            field,
            schema,
            direction,
            implemented_types,
            class_names,
            active_generics,
            used_type_vars,
        )?;
        all_fields.extend(flattened_fields);
    }

    let struct_template = templates::DataClass {
        name: struct_name.to_string(),
        description: Some(struct_def.description().to_string()),
        fields: all_fields,
        is_tuple: false,
        is_generic: !active_generics.is_empty(),
        generic_params: active_generics.to_vec(),
        flattened_groups,
    };

    let rendered = struct_template.render();
    Ok(rendered)
}

/// Validate that all type references in the schema exist
/// Drop every `PhantomData<T>` field from every struct/variant in
/// both input and output typespaces. PhantomData is purely a Rust
/// type-system marker — serde renders it as `null` and the field
/// carries no information for a wire consumer. Leaving it in the
/// schema forced the Python codegen to render
/// `std.marker.PhantomData[T]` annotations that didn't resolve.
fn strip_phantom_data_fields(schema: &mut Schema) {
    fn strip_from_typespace(
        typespace_name_iter: impl IntoIterator<Item = String>,
        ts: &mut reflectapi_schema::Typespace,
    ) {
        for name in typespace_name_iter {
            let Some(ty) = ts.get_type_mut(&name) else {
                continue;
            };
            match ty {
                reflectapi_schema::Type::Struct(s) => {
                    s.fields
                        .retain(|f| f.type_ref.name != "std::marker::PhantomData");
                }
                reflectapi_schema::Type::Enum(e) => {
                    for v in &mut e.variants {
                        v.fields
                            .retain(|f| f.type_ref.name != "std::marker::PhantomData");
                    }
                }
                _ => {}
            }
        }
    }
    let input_names: Vec<String> = schema
        .input_types
        .types()
        .map(|t| t.name().to_string())
        .collect();
    strip_from_typespace(input_names, &mut schema.input_types);
    let output_names: Vec<String> = schema
        .output_types
        .types()
        .map(|t| t.name().to_string())
        .collect();
    strip_from_typespace(output_names, &mut schema.output_types);
}

/// Walk every input/output struct in the schema and return `true` if
/// any field may be omitted. Used to
/// decide whether to import `ReflectapiPartialModel` into the generated
/// bundle. Cheap — runs once per generation.
fn schema_has_partial_field(schema: &Schema) -> bool {
    fn iter_typespace_has_partial(typespace: &reflectapi_schema::Typespace) -> bool {
        typespace.types().any(|t| match t {
            reflectapi_schema::Type::Struct(s) => s.fields().any(|field| !field.required),
            reflectapi_schema::Type::Enum(e) => e
                .variants
                .iter()
                .any(|v| v.fields().any(|field| !field.required)),
            _ => false,
        })
    }
    iter_typespace_has_partial(&schema.input_types)
        || iter_typespace_has_partial(&schema.output_types)
}

fn validate_type_references(schema: &Schema) -> anyhow::Result<()> {
    // Collect all defined types
    let mut defined_types = HashSet::new();

    // Add input types
    for type_def in schema.input_types().types() {
        defined_types.insert(type_def.name().to_string());
    }

    // Add output types
    for type_def in schema.output_types().types() {
        defined_types.insert(type_def.name().to_string());
    }

    // Also add primitive types that are always valid
    let primitives = vec![
        "bool",
        "i8",
        "i16",
        "i32",
        "i64",
        "i128",
        "isize",
        "u8",
        "u16",
        "u32",
        "u64",
        "u128",
        "usize",
        "f32",
        "f64",
        "char",
        "str",
        "String",
        "std::vec::Vec",
        "std::collections::HashMap",
        "std::collections::HashSet",
        "std::collections::BTreeMap",
        "std::collections::BTreeSet",
        "Option",
        "Result",
        "std::sync::Arc",
        "std::rc::Rc",
        "Box",
        "chrono::DateTime",
        "chrono::NaiveDateTime",
        "chrono::NaiveDate",
        "chrono::Utc",
        "chrono::Local",
        "chrono::FixedOffset",
        "uuid::Uuid",
        "url::Url",
        "std::time::Duration",
    ];
    for primitive in primitives {
        defined_types.insert(primitive.to_string());
    }

    // Check all type references
    let mut errors = Vec::new();

    // Check input types
    for type_def in schema.input_types().types() {
        let type_name = type_def.name();
        match type_def {
            reflectapi_schema::Type::Struct(struct_def) => {
                // Check field types
                for field in struct_def.fields.iter() {
                    validate_type_ref(
                        &field.type_ref,
                        &defined_types,
                        &mut errors,
                        &format!("struct {}, field {}", type_name, field.name()),
                    );
                }
            }
            reflectapi_schema::Type::Enum(enum_def) => {
                // Check variant field types
                for variant in &enum_def.variants {
                    use reflectapi_schema::Fields;
                    match &variant.fields {
                        Fields::Named(fields) => {
                            for field in fields {
                                validate_type_ref(
                                    &field.type_ref,
                                    &defined_types,
                                    &mut errors,
                                    &format!(
                                        "enum {}, variant {}, field {}",
                                        type_name,
                                        variant.name(),
                                        field.name()
                                    ),
                                );
                            }
                        }
                        Fields::Unnamed(fields) => {
                            for (i, field) in fields.iter().enumerate() {
                                validate_type_ref(
                                    &field.type_ref,
                                    &defined_types,
                                    &mut errors,
                                    &format!(
                                        "enum {}, variant {}, field {}",
                                        type_name,
                                        variant.name(),
                                        i
                                    ),
                                );
                            }
                        }
                        Fields::None => {}
                    }
                }
            }
            _ => {} // Primitive types don't have references
        }
    }

    // Check output types (if different from input types)
    for type_def in schema.output_types().types() {
        let type_name = type_def.name();
        // Skip if already checked as input type
        if schema.input_types().has_type(type_name) {
            continue;
        }
        match type_def {
            reflectapi_schema::Type::Struct(struct_def) => {
                // Check field types
                for field in struct_def.fields.iter() {
                    validate_type_ref(
                        &field.type_ref,
                        &defined_types,
                        &mut errors,
                        &format!("struct {}, field {}", type_name, field.name()),
                    );
                }
            }
            reflectapi_schema::Type::Enum(enum_def) => {
                // Check variant field types
                for variant in &enum_def.variants {
                    use reflectapi_schema::Fields;
                    match &variant.fields {
                        Fields::Named(fields) => {
                            for field in fields {
                                validate_type_ref(
                                    &field.type_ref,
                                    &defined_types,
                                    &mut errors,
                                    &format!(
                                        "enum {}, variant {}, field {}",
                                        type_name,
                                        variant.name(),
                                        field.name()
                                    ),
                                );
                            }
                        }
                        Fields::Unnamed(fields) => {
                            for (i, field) in fields.iter().enumerate() {
                                validate_type_ref(
                                    &field.type_ref,
                                    &defined_types,
                                    &mut errors,
                                    &format!(
                                        "enum {}, variant {}, field {}",
                                        type_name,
                                        variant.name(),
                                        i
                                    ),
                                );
                            }
                        }
                        Fields::None => {}
                    }
                }
            }
            _ => {} // Primitive types don't have references
        }
    }

    if !errors.is_empty() {
        return Err(anyhow::anyhow!(
            "Type validation errors:\n{}",
            errors.join("\n")
        ));
    }

    Ok(())
}

fn validate_type_ref(
    type_ref: &TypeReference,
    defined_types: &HashSet<String>,
    errors: &mut Vec<String>,
    context: &str,
) {
    // Check if the base type exists
    if !defined_types.contains(&type_ref.name) {
        // Check if it might be a generic parameter (single uppercase letter or common generic names)
        let is_generic = type_ref.name.len() <= 3
            && type_ref
                .name
                .chars()
                .all(|c| c.is_uppercase() || c.is_ascii_digit());

        // Also check if it looks like a local type (no :: in the name)
        // These might be defined elsewhere in the same module/schema
        let is_local_type = !type_ref.name.contains("::");

        if !is_generic && !is_local_type {
            errors.push(format!(
                "Unknown type '{}' referenced in {}",
                type_ref.name, context
            ));
        }
    }

    // Recursively check type arguments
    for arg in type_ref.type_arguments() {
        validate_type_ref(arg, defined_types, errors, context);
    }
}

/// Generates the Python client package: each file's path and contents.
pub fn generate_files(schema: Schema, config: &Config) -> anyhow::Result<BTreeMap<String, String>> {
    let generation = build_python_generation(schema, config)?;
    render_package_files(generation, config)
}

#[cfg(test)]
fn generate_init_py(config: &Config) -> String {
    let mut imports = vec!["AsyncClient"];

    if config.generate_sync {
        imports.push("Client");
    }

    let imports_list = format!("{imports:?}");
    format!(
        r#"{}
    from ._client import {}

    __all__ = {}
    "#,
        templates::header_docstring(&config.package_name, ""),
        imports.join(", "),
        imports_list
    )
}

struct PythonGeneration {
    preamble: String,
    /// `preamble` plus the imports the client code's deprecation warnings need.
    client_preamble: String,
    schema_name: String,
    schema_description: String,
    module_tree: templates::Module,
    rebuild_models: Vec<String>,
    client_code: String,
    testing_code: Option<String>,
}

fn collect_type_refs(type_ref: &TypeReference, type_refs: &mut Vec<TypeReference>) {
    type_refs.push(type_ref.clone());
    for argument in type_ref.type_arguments() {
        collect_type_refs(argument, type_refs);
    }
}

fn collect_concrete_type_refs(schema: &Schema) -> Vec<TypeReference> {
    let mut type_refs = Vec::new();

    for function in schema.functions() {
        if let Some(input_type) = &function.input_type {
            collect_type_refs(input_type, &mut type_refs);
        }
        if let Some(input_headers) = &function.input_headers {
            collect_type_refs(input_headers, &mut type_refs);
        }
        match &function.output_type {
            OutputType::Complete {
                output_type: Some(output_type),
            } => collect_type_refs(output_type, &mut type_refs),
            OutputType::Stream { item_type } => collect_type_refs(item_type, &mut type_refs),
            OutputType::Complete { output_type: None } => {}
        }
        if let Some(error_type) = &function.error_type {
            collect_type_refs(error_type, &mut type_refs);
        }
        if let Some(response_headers) = &function.response_headers {
            collect_type_refs(response_headers, &mut type_refs);
        }
    }

    type_refs
}

fn type_ref_pascal_suffix(type_ref: &TypeReference) -> String {
    let mut suffix = python_class_name(&type_ref.name, &BTreeMap::new());
    for argument in &type_ref.arguments {
        suffix.push_str(&type_arg_pascal_suffix(argument));
    }
    suffix
}

fn type_arg_pascal_suffix(argument: &TypeArgument) -> String {
    match argument {
        TypeArgument::Type(type_ref) => type_ref_pascal_suffix(type_ref),
        TypeArgument::Const(value) => python_class_name(&value.to_string(), &BTreeMap::new()),
        _ => unimplemented!("a type argument this generator doesn't know: {argument:?}"),
    }
}

fn concrete_type_ref_name(type_ref: &TypeReference) -> String {
    format!(
        "{}{}",
        python_class_name(&type_ref.name, &BTreeMap::new()),
        type_ref
            .arguments
            .iter()
            .map(type_arg_pascal_suffix)
            .collect::<Vec<_>>()
            .join("")
    )
}

fn substitute_type_params(
    type_ref: &TypeReference,
    substitutions: &BTreeMap<String, TypeArgument>,
) -> TypeReference {
    if type_ref.arguments.is_empty() {
        if let Some(TypeArgument::Type(substitution)) = substitutions.get(&type_ref.name) {
            return substitution.clone();
        }
    }

    TypeReference::new(
        type_ref.name.clone(),
        type_ref
            .arguments
            .iter()
            .map(|argument| match argument {
                // A parameter as an argument takes its argument, which may be a const generic's
                // value.
                TypeArgument::Type(argument) => match substitutions.get(&argument.name) {
                    Some(substitution) if argument.arguments.is_empty() => substitution.clone(),
                    _ => substitute_type_params(argument, substitutions).into(),
                },
                value => value.clone(),
            })
            .collect(),
    )
}

fn concrete_struct_from_type_ref(
    type_ref: &TypeReference,
    struct_def: &reflectapi_schema::Struct,
) -> reflectapi_schema::Struct {
    let substitutions: BTreeMap<String, TypeArgument> = struct_def
        .parameters
        .iter()
        .zip(type_ref.arguments.iter())
        .map(|(parameter, argument)| (parameter.name.clone(), argument.clone()))
        .collect();

    let mut concrete = struct_def.clone();
    concrete.name = concrete_type_ref_name(type_ref);
    concrete.parameters.clear();

    match &mut concrete.fields {
        reflectapi_schema::Fields::Named(fields) | reflectapi_schema::Fields::Unnamed(fields) => {
            for field in fields {
                field.type_ref = substitute_type_params(&field.type_ref, &substitutions);
            }
        }
        reflectapi_schema::Fields::None => {}
    }

    concrete
}

fn render_concrete_flattened_generic_structs(
    schema: &Schema,
    implemented_types: &BTreeMap<String, String>,
    class_names: &BTreeMap<String, String>,
) -> anyhow::Result<BTreeMap<String, String>> {
    let mut rendered_types = BTreeMap::new();
    let mut used_type_vars = BTreeSet::new();

    for type_ref in collect_concrete_type_refs(schema) {
        if type_ref.arguments.is_empty()
            || rendered_types.contains_key(&concrete_type_ref_name(&type_ref))
        {
            continue;
        }

        let Some(Type::Struct(struct_def)) = schema.get_type(&type_ref.name) else {
            continue;
        };
        if struct_def.parameters.is_empty() || !struct_def.fields().any(|field| field.flattened()) {
            continue;
        }

        let concrete = concrete_struct_from_type_ref(&type_ref, struct_def);
        let rendered = render_struct(
            &concrete,
            schema,
            implemented_types,
            class_names,
            &mut used_type_vars,
        )?;
        rendered_types.insert(concrete.name.clone(), rendered);
    }

    Ok(rendered_types)
}

/// Build a tree of namespace modules from rendered type strings.
///
/// Each original type name is split on `::`.  The last segment is the leaf
/// type (already rendered); the preceding segments define the namespace path.
/// The rendered code for each type is placed into the leaf module.
fn modules_from_rendered_types(
    original_type_names: Vec<String>,
    mut rendered_types: BTreeMap<String, String>,
) -> templates::Module {
    use indexmap::IndexMap;

    let mut root_module = templates::Module {
        name: String::new(),
        types: vec![],
        submodules: IndexMap::new(),
    };

    for original_type_name in original_type_names {
        let mut module = &mut root_module;
        let mut parts: Vec<&str> = original_type_name.split("::").collect();
        parts.pop(); // Remove the leaf type name — already embedded in the rendered code.
        for part in parts {
            module = module
                .submodules
                .entry(part.to_string())
                .or_insert_with(|| templates::Module {
                    name: part.to_string(),
                    types: vec![],
                    submodules: IndexMap::new(),
                });
        }
        if let Some(rendered_type) = rendered_types.remove(&original_type_name) {
            module.types.push(templates::ModuleType {
                rendered: rendered_type,
                rust_path: original_type_name.clone(),
            });
        }
    }

    root_module
}

fn build_python_generation(
    mut schema: Schema,
    config: &Config,
) -> anyhow::Result<PythonGeneration> {
    super::validate_response_enums(&schema)?;
    schema.strip_hidden_fields();
    // `PhantomData<T>` is a Rust-only type-system marker — it carries
    // no wire data. Strip every such field before rendering so the
    // Python model doesn't reference a non-existent
    // `std.marker.PhantomData`.
    strip_phantom_data_fields(&mut schema);
    schema_codegen::relax_deprecated_response_fields(&mut schema);

    // Consolidate input/output types FIRST so both the SemanticSchema and
    // the raw Schema share the same unified type names.
    let all_type_names = schema.consolidate_types();
    // Pydantic cannot represent `serde(flatten)` over a generic parameter
    // at runtime — the inner T's wire-level fields would silently be
    // dropped. Monomorphize: emit one concrete class per (struct, args)
    // pair so the flatten resolves against a concrete type.
    monomorphize_flatten_generics(&mut schema)?;
    let implemented_types = build_implemented_types();
    validate_type_references(&schema)?;

    // Build the semantic IR with a codegen-specific pipeline that skips
    // TypeConsolidation (already done above) and NamingResolution (which
    // would rename types and create a name-domain mismatch with the raw
    // Schema). Only CircularDependencyResolution runs.
    let semantic = schema_codegen::Normalizer::new()
        .normalize_with_pipeline(
            &schema,
            schema_codegen::PipelineBuilder::new()
                .consolidation(schema_codegen::Consolidation::Skip)
                .naming(schema_codegen::Naming::Skip)
                .build(),
        )
        .map_err(|errors| {
            anyhow::anyhow!(
                "Schema normalization failed: {}",
                errors
                    .iter()
                    .map(|e| e.to_string())
                    .collect::<Vec<_>>()
                    .join("; ")
            )
        })?;

    let mut generated_code = Vec::new();

    // Generate file header
    let file_header = templates::FileHeader {
        schema_name: schema.name.clone(),
        schema_description: schema.description.clone(),
    };
    generated_code.push(file_header.render());
    let python_metadata = collect_python_metadata_usage(&all_type_names);

    // Types that are mapped directly to Python primitives / built-ins
    // and so don't need a generated class.
    let mut non_rendered_types = python_metadata.runtime_provided_types.clone();
    non_rendered_types.insert("std::option::Option".to_string());
    // `reflectapi::Option<T>` renders as `T | None` at every use site
    // (its three states are carried by `model_fields_set` on the
    // containing `ReflectapiPartialModel`). The schema still declares
    // it as a tagged enum, so without this exclusion the codegen would
    // emit a parallel ADT (`ReflectapiOption`, `ReflectapiOptionSome`,
    // …) that nothing references.
    non_rendered_types.insert("reflectapi::Option".to_string());

    // Use the semantic IR for import detection — iterate types once,
    // matching on SemanticType which provides the fully resolved view.
    // Types that are never rendered must not pull in imports.
    let rendered_types = || {
        semantic
            .types()
            .filter(|t| !non_rendered_types.contains(t.name()))
    };
    let has_enums = rendered_types().any(|t| matches!(t, schema_codegen::SemanticType::Enum(_)));

    let (has_literal, has_discriminated_unions, has_externally_tagged_enums, has_tuple_structs) = {
        let mut has_literal = false;
        let mut has_discriminated_unions = false;
        let mut has_externally_tagged_enums = false;
        let mut has_tuple_structs = false;

        for sem_type in rendered_types() {
            match sem_type {
                schema_codegen::SemanticType::Enum(sem_enum) => {
                    match &sem_enum.representation {
                        reflectapi_schema::Representation::Internal { .. }
                        | reflectapi_schema::Representation::Adjacent { .. } => {
                            // Both internally and adjacently tagged enums now use
                            // Literal discriminator fields + Pydantic discriminated unions
                            has_literal = true;
                            has_discriminated_unions = true;
                        }
                        reflectapi_schema::Representation::External => {
                            let has_complex_variants = sem_enum.variants.values().any(|v| {
                                !matches!(v.field_style, schema_codegen::FieldStyle::Unit)
                            });
                            if has_complex_variants {
                                has_externally_tagged_enums = true;
                            }
                        }
                        reflectapi_schema::Representation::None => {
                            // Unit and tuple-like untagged variants render as RootModels.
                            if sem_enum.variants.values().any(|variant| {
                                !matches!(variant.field_style, schema_codegen::FieldStyle::Named)
                            }) {
                                has_tuple_structs = true;
                            }
                        }
                    }
                }
                schema_codegen::SemanticType::Struct(sem_struct) => {
                    if sem_struct.is_tuple && sem_struct.fields.len() > 1 {
                        has_tuple_structs = true;
                    }
                }
                schema_codegen::SemanticType::Primitive(_) => {}
            }
        }
        (
            has_literal,
            has_discriminated_unions,
            has_externally_tagged_enums,
            has_tuple_structs,
        )
    };

    let has_warnings = schema.functions().any(|f| f.deprecated());
    let has_streaming = schema
        .functions()
        .any(|f| matches!(f.output_type, OutputType::Stream { .. }));
    let has_partial_models = schema_has_partial_field(&schema);
    let has_forward_compatible_enums = schema
        .output_types
        .types()
        .any(|t| matches!(t, Type::Enum(e) if e.open || e.variants.iter().any(|v| v.other)));
    let has_typed_flattened_enum = schema
        .input_types
        .types()
        .chain(schema.output_types.types())
        .any(|t| {
        let Type::Struct(struct_def) = t else {
            return false;
        };
        struct_def.fields.iter().filter(|f| f.flattened()).any(|field| {
            matches!(
                schema.get_type(resolve_flattened_type_name(&field.type_ref)),
                Some(Type::Enum(enum_def))
                    if ((enum_def.open || enum_def.variants.iter().any(|v| v.other))
                        && matches!(enum_def.representation, reflectapi_schema::Representation::Internal { .. } | reflectapi_schema::Representation::Adjacent { .. }))
                        || matches!(enum_def.representation, reflectapi_schema::Representation::External)
            )
        })
    });

    // Generate imports
    let mut imports = templates::Imports {
        has_async: config.generate_async,
        has_sync: config.generate_sync,
        has_testing: config.generate_testing,
        has_enums,
        has_warnings,
        extra_stdlib_imports: python_metadata.stdlib_imports.iter().cloned().collect(),
        extra_runtime_imports: python_metadata.runtime_imports.iter().cloned().collect(),
        has_generics: true,
        has_annotated: true, // Always include for external type fallbacks
        has_literal,
        has_discriminated_unions,
        has_externally_tagged_enums,
        has_tuple_structs,
        global_type_vars: Vec::new(), // Will be added later after tracking usage
        has_streaming,
        has_partial_models,
        has_forward_compatible_enums,
        has_typed_flattened_enum,
        has_field_validators: false,
        has_model_validators: false,
        has_new_types: false,
    };
    // Only the client code warns about deprecated methods, so model modules
    // get the imports without `warnings` and `typing_extensions`.
    let imports_index = generated_code.len();
    generated_code.push(generate_optimized_imports(&templates::Imports {
        has_warnings: false,
        ..imports.clone()
    }));

    let class_names = build_python_class_name_map(
        semantic
            .types()
            .filter(|st| !non_rendered_types.contains(st.name()))
            .map(|st| st.name()),
    );

    // Build the set of Python class names that will be emitted, so we can
    // detect TypeVar-vs-class name collisions below.
    let emitted_class_names: HashSet<String> = class_names.values().cloned().collect();

    // Collect TypeVars used across all types, using semantic IR ordering.
    // Since the codegen pipeline skips NamingResolution, sem_type.name()
    // matches the raw Schema's type names exactly — no original_name bridging needed.
    let mut used_type_vars: BTreeSet<String> = BTreeSet::new();
    for sem_type in semantic.types() {
        let type_name = sem_type.name();
        if non_rendered_types.contains(type_name) {
            continue;
        }
        let type_def = match schema.get_type(type_name) {
            Some(t) => t,
            None => continue,
        };

        // Collect TypeVars from this type
        collect_type_vars_from_type(type_def, &schema, &implemented_types, &mut used_type_vars)?;
    }

    // Build a rename map for TypeVars that collide with class names.
    // When a Rust type parameter has the same name as a top-level type
    // (e.g., `Identity` is both a type parameter and a struct), the class
    // definition would overwrite the TypeVar. We prefix these with `_T_`
    // so the TypeVar and class can coexist in Python's single namespace.
    let typevar_rename_map: BTreeMap<String, String> = used_type_vars
        .iter()
        .filter(|tv| emitted_class_names.contains(tv.as_str()))
        .map(|tv| (tv.clone(), format!("_T_{tv}")))
        .collect();

    // Apply the rename map to the schema's type parameter names and type
    // references. This ensures all downstream rendering functions
    // automatically use the renamed TypeVar names without needing to
    // thread a rename map through every function signature.
    if !typevar_rename_map.is_empty() {
        rename_type_params_in_schema(&mut schema, &typevar_rename_map);
    }

    // Apply renames to the used_type_vars set
    let renamed_type_vars: BTreeSet<String> = used_type_vars
        .iter()
        .map(|tv| {
            typevar_rename_map
                .get(tv)
                .cloned()
                .unwrap_or_else(|| tv.clone())
        })
        .collect();

    // Generate TypeVar declarations
    if !renamed_type_vars.is_empty() {
        generated_code.push("".to_string());
        generated_code.push("# Type variables for generic types".to_string());
        generated_code.push("".to_string());
        for type_var in &renamed_type_vars {
            generated_code.push(format!("{type_var} = TypeVar(\"{type_var}\")"));
        }
        generated_code.push("".to_string());
    }

    // Render all types (models and enums)
    let mut rendered_types = BTreeMap::new();

    // Use SemanticSchema for type ordering — it provides deterministic
    // BTreeMap ordering from the Normalizer's dependency analysis.
    // Names match the raw Schema directly (no NamingResolution was applied).
    let mut rendered_type_names_in_order: Vec<String> = Vec::new();

    for sem_type in semantic.types() {
        let type_name = sem_type.name().to_string();

        if non_rendered_types.contains(&type_name) {
            continue;
        }

        let type_def = match schema.get_type(&type_name) {
            Some(t) => t,
            None => {
                continue;
            }
        };

        // TypeVars have already been collected, use empty set for rendering
        let mut dummy_type_vars = BTreeSet::new();
        let rendered = render_type(
            type_def,
            &schema,
            &implemented_types,
            &class_names,
            &mut dummy_type_vars,
        )?;

        // Only store non-empty renders (excludes unwrapped tuple structs)
        if !rendered.trim().is_empty() {
            rendered_types.insert(type_name.clone(), rendered);
            rendered_type_names_in_order.push(type_name);
        }
    }

    for (type_name, rendered) in
        render_concrete_flattened_generic_structs(&schema, &implemented_types, &class_names)?
    {
        rendered_types.insert(type_name.clone(), rendered);
        rendered_type_names_in_order.push(type_name);
    }

    // Collect rendered type keys before passing ownership to the module tree builder.
    imports.has_field_validators = rendered_types
        .values()
        .any(|code| code.contains("@field_validator("));
    imports.has_model_validators = rendered_types
        .values()
        .any(|code| code.contains("@model_validator("));
    imports.has_new_types = rendered_types
        .values()
        .any(|code| code.contains(" = NewType("));
    // Flattening can synthesize omittable fields from required children.
    imports.has_partial_models |= rendered_types
        .values()
        .any(|code| code.contains("(ReflectapiPartialModel"));
    // A distinct type's `NewType` is a function, not a model: it has nothing
    // to rebuild and no testing strategy of its own.
    let rendered_type_keys: Vec<String> = rendered_types
        .iter()
        .filter(|(_, code)| !code.contains(" = NewType("))
        .map(|(name, _)| name.clone())
        .collect();

    // Build namespace module tree. Single-file output still renders this tree
    // as aliases; multi-file output writes each node as a real Python module.
    let module_tree = modules_from_rendered_types(rendered_type_names_in_order, rendered_types);

    // TypeVar declarations are now generated at the top of the file (after imports)

    // Generate client class with nested method organization.
    // Use SemanticSchema for deterministic function ordering, but
    // look up raw Function objects for rendering (render_function
    // needs the raw TypeReference fields).
    let raw_functions_by_name: BTreeMap<String, &Function> =
        schema.functions().map(|f| (f.name.clone(), f)).collect();

    // Each route is a method at its dotted name's path, as in the Rust and
    // TypeScript clients: `admin.users.get` is `client.admin.users.get`.
    let mut root = templates::FunctionGroup::default();
    let mut legacy_paths = Vec::new();
    for sem_func in semantic.functions() {
        let function_schema = match raw_functions_by_name.get(&sem_func.name) {
            Some(f) => f,
            None => continue,
        };
        let mut function =
            render_function(function_schema, &schema, &implemented_types, &class_names)?;
        let path = python_route_path(&sem_func.name, &function.name);
        let legacy_path = legacy_python_route_path(&sem_func.name, &function.name);
        if legacy_path != path {
            legacy_paths.push((legacy_path, path.join(".")));
        }

        let (method_name, group_path) = path.split_last().unwrap();
        let mut group = &mut root;
        for depth in 1..=group_path.len() {
            group = group.subgroup(&group_path[..depth]);
        }
        if !group_path.is_empty() {
            function.original_name = Some(function.name.clone());
            function.name = method_name.clone();
        }
        group.functions.push(function);
    }

    root.call_routes_named_as_subgroups();

    // The paths of the grouping the Python client used before, which split a
    // name at its first `_`, remain as deprecated aliases where no new name
    // takes them.
    for (legacy_path, new_path) in legacy_paths {
        let alias = templates::Alias {
            name: legacy_path.last().unwrap().clone(),
            old_path: legacy_path.join("."),
            new_path,
        };
        let group = match &legacy_path[..] {
            [_] => &mut root,
            // A legacy group may share a new group's name, but not a method's
            // or another alias's.
            [group_name, _]
                if !root.has_member(group_name) || root.subgroups.contains_key(group_name) =>
            {
                root.subgroup(&legacy_path[..1])
            }
            _ => continue,
        };
        if !group.has_member(&alias.name) {
            group.aliases.push(alias);
        }
    }
    imports.has_warnings |= root.has_aliases();
    // A group's class shares the module with the models in single-file output.
    let mut taken_class_names = emitted_class_names.clone();
    taken_class_names.extend(["Client".to_string(), "AsyncClient".to_string()]);
    root.assign_class_names(&mut taken_class_names);

    let client_template = templates::ClientClass {
        class_name: "Client".to_string(),
        async_class_name: "AsyncClient".to_string(),
        root,
        generate_async: config.generate_async,
        generate_sync: config.generate_sync,
        base_url: config.base_url.clone(),
    };
    let client_code = client_template.render();

    // Rebuild models in a loop — per-type try/except so one failure
    // doesn't skip all rebuilds. Use flat class names, not namespace-dotted
    // refs, since these are module-level definitions.
    let rebuild_models: Vec<String> = rendered_type_keys
        .iter()
        .filter(|n| !n.starts_with("std::") && !super::is_reflectapi_type(n))
        .map(|n| python_class_name(n, &class_names))
        .collect();
    // Generate testing utilities if requested
    let testing_code = if config.generate_testing {
        // contains user-defined types that have Pydantic classes generated for them.
        // Note types with fallbacks to primitives are not added.
        let mut user_defined_types: Vec<String> = rendered_type_keys
            .iter()
            .map(|original_name| type_name_to_python_ref(original_name, &class_names))
            .collect();
        user_defined_types.sort();

        let testing_template = templates::TestingModule {
            types: user_defined_types,
        };
        Some(testing_template.render())
    } else {
        None
    };

    generated_code[imports_index] = generate_optimized_imports(&templates::Imports {
        has_warnings: false,
        ..imports.clone()
    });
    let preamble = generated_code.join("\n\n");
    generated_code[imports_index] = generate_optimized_imports(&imports);
    Ok(PythonGeneration {
        preamble,
        client_preamble: generated_code.join("\n\n"),
        schema_name: schema.name.clone(),
        schema_description: schema.description.clone(),
        module_tree,
        rebuild_models,
        client_code,
        testing_code,
    })
}

/// A route's attribute path from the client: its name's `.`-separated
/// segments, the last the method. A name with no `.`, or an empty segment, is
/// a method of the client, `top_level_name`.
fn python_route_path(name: &str, top_level_name: &str) -> Vec<String> {
    let segments: Vec<&str> = name.split('.').collect();
    if segments.len() == 1 || segments.contains(&"") {
        return vec![top_level_name.to_string()];
    }
    let (method, groups) = segments.split_last().unwrap();
    groups
        .iter()
        .map(|group| safe_python_identifier(group))
        .chain([safe_python_identifier_with_context(
            method,
            IdentifierContext::Method,
        )])
        .collect()
}

/// The path the Python client gave a route before it grouped on `.` alone
/// (#249): a group and method split at the first `_` that has a character on
/// each side, or else at such a `.`.
fn legacy_python_route_path(name: &str, top_level_name: &str) -> Vec<String> {
    let inner = |separator| {
        name.find(separator)
            .filter(|&pos| pos > 0 && pos + 1 < name.len())
    };
    match inner('_').or_else(|| inner('.')) {
        Some(pos) => vec![
            safe_python_identifier(&name[..pos]),
            safe_python_identifier_with_context(&name[pos + 1..], IdentifierContext::Method),
        ],
        None => vec![top_level_name.to_string()],
    }
}

/// The client as one module's source; for tests of the generator.
#[doc(hidden)]
pub fn generate(schema: Schema, config: &Config) -> anyhow::Result<String> {
    let generation = build_python_generation(schema, config)?;
    let mut generated_code = Vec::new();
    generated_code.push(generation.client_preamble);

    let module_tree_code = generation.module_tree.render();
    if !module_tree_code.trim().is_empty() {
        generated_code.push(module_tree_code);
    }

    generated_code.push(generation.client_code);
    generated_code.push(render_external_types_and_rebuilds(
        &generation.rebuild_models,
    ));

    if let Some(testing_code) = generation.testing_code {
        generated_code.push(testing_code);
    }

    let result = generated_code.join("\n\n");

    if config.format {
        format_python_code(&result)
    } else {
        Ok(basic_python_format(&result))
    }
}

fn render_external_type_aliases() -> String {
    [
        "# External type definitions",
        "StdNumNonZeroU32 = Annotated[int, \"Rust NonZero u32 type\"]",
        "StdNumNonZeroU64 = Annotated[int, \"Rust NonZero u64 type\"]",
        "StdNumNonZeroI32 = Annotated[int, \"Rust NonZero i32 type\"]",
        "StdNumNonZeroI64 = Annotated[int, \"Rust NonZero i64 type\"]",
        "",
    ]
    .join("\n")
}

fn render_external_types_and_rebuilds(rebuild_models: &[String]) -> String {
    let mut external_types_and_rebuilds = vec![
        render_external_type_aliases(),
        "# Rebuild models to resolve forward references".to_string(),
    ];

    if !rebuild_models.is_empty() {
        // Same strict-rebuild contract as `render_rebuild_file` (see
        // its comment for the rationale).
        external_types_and_rebuilds.push(format!(
            "_rebuild_errors: list[str] = []\n\
             for _model in [\n    {},\n]:\n\
             \x20   if not hasattr(_model, \"model_rebuild\"):\n\
             \x20       continue\n\
             \x20   try:\n\
             \x20       _model.model_rebuild()\n\
             \x20   except Exception as _exc:\n\
             \x20       _rebuild_errors.append(\
             f\"  - {{_model.__name__}}: {{type(_exc).__name__}}: {{_exc}}\")\n\
             if _rebuild_errors:\n\
             \x20   raise RuntimeError(\n\
             \x20       \"reflectapi: failed to rebuild \" + str(len(_rebuild_errors)) + \
             \" generated model(s). This usually means the codegen emitted an annotation \
             pointing at a symbol that was never defined (a dangling type reference). \
             Fix the codegen rather than catching this error.\\n\" + \
             \"\\n\".join(_rebuild_errors)\n\
             \x20   )",
            rebuild_models.join(",\n    ")
        ));
    }
    external_types_and_rebuilds.push("".to_string());
    external_types_and_rebuilds.join("\n")
}

fn safe_python_module_segment(segment: &str) -> String {
    const PYTHON_KEYWORDS: &[&str] = &[
        "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class",
        "continue", "def", "del", "elif", "else", "except", "finally", "for", "from", "global",
        "if", "import", "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return",
        "try", "while", "with", "yield",
    ];

    let mut result: String = segment
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();

    if result.is_empty() {
        result.push('_');
    }
    if result.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        result.insert(0, '_');
    }
    if PYTHON_KEYWORDS.contains(&result.as_str()) {
        result.push('_');
    }
    result
}

/// Name bound by a `type Name[T] = ...` statement, as emitted for generic
/// untagged unions.
fn pep695_alias_name(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("type ")?;
    let end = rest.find(['[', ' '])?;
    Some(&rest[..end])
}

fn extract_defined_python_names(type_code: &str) -> Vec<String> {
    let mut names = Vec::new();
    for line in type_code.lines() {
        if line.starts_with(' ') || line.starts_with('\t') {
            continue;
        }
        let trimmed = line.trim();
        if let Some(name) = pep695_alias_name(trimmed) {
            names.push(name.to_string());
        } else if let Some(rest) = trimmed.strip_prefix("class ") {
            if let Some(paren) = rest.find('(') {
                let name = &rest[..paren];
                if !name.is_empty() {
                    names.push(name.to_string());
                }
            } else if let Some(colon) = rest.find(':') {
                let name = &rest[..colon];
                if !name.is_empty() {
                    names.push(name.to_string());
                }
            }
        } else if let Some(eq_pos) = trimmed.find(" = ") {
            let name = &trimmed[..eq_pos];
            let value = trimmed[eq_pos + 3..].trim();
            if name.chars().next().is_some_and(|c| c.is_ascii_uppercase())
                && !name.chars().all(|c| c.is_ascii_uppercase() || c == '_')
                && !name.ends_with("Variants")
                && name.len() > 2
                && !value.contains("TypeVar")
            {
                names.push(name.to_string());
            }
        }
    }
    names
}

fn flat_namespace_prefix(ns_path: &[String]) -> String {
    ns_path
        .iter()
        .map(|seg| {
            seg.replace("::", "_")
                .split('_')
                .map(|word| {
                    let mut chars = word.chars();
                    match chars.next() {
                        None => String::new(),
                        Some(first) => first.to_uppercase().chain(chars).collect(),
                    }
                })
                .collect::<Vec<_>>()
                .join("")
        })
        .collect::<Vec<_>>()
        .join("")
}

/// Disambiguated flat class names for *colliding* leaf names, keyed by the
/// owning namespace module path.
///
/// A leaf "collides" when a sub-namespace defines a type whose short
/// (prefix-stripped) name equals a *root* type name. Every namespace module
/// imports all root types via `from .._types import ...`, so exposing the
/// short name as a bare alias to a different local class would shadow that
/// import — and that shadowing is the root of #161: `_types.<Leaf>` and
/// `<ns>.<Leaf>` then resolve to two distinct classes, and field annotations
/// silently bind to the wrong one.
#[derive(Default)]
struct CollisionRegistry {
    by_module: BTreeMap<Vec<String>, BTreeMap<String, String>>,
}

impl CollisionRegistry {
    /// Colliding `leaf -> flat name` entries owned by `ns_path`.
    fn for_module(&self, ns_path: &[String]) -> BTreeMap<String, String> {
        self.by_module.get(ns_path).cloned().unwrap_or_default()
    }
}

fn collect_collisions(
    module: &templates::Module,
    ns_path: &[String],
    root_type_names: &BTreeSet<String>,
    by_module: &mut BTreeMap<Vec<String>, BTreeMap<String, String>>,
) {
    if !ns_path.is_empty() {
        // Derive collisions from the module's *actual* public aliases.
        // `module_aliases` emits both a prefix-stripped alias and a Rust-leaf
        // alias, and either can shadow a same-named root type imported via
        // `from .._types import ...`. Checking only the stripped form would
        // miss e.g. a namespaced `OrderInsertData` whose flat name de-stutters
        // to `MyapiOrderInsertData`: there the *Rust-leaf* alias
        // (`OrderInsertData = MyapiOrderInsertData`) is the colliding one.
        let collisions: BTreeMap<String, String> = module_aliases(module, ns_path)
            .into_iter()
            .filter(|(alias, flat)| alias != flat && root_type_names.contains(alias))
            .collect();
        if !collisions.is_empty() {
            by_module.insert(ns_path.to_vec(), collisions);
        }
    }

    for sub in module.submodules.values() {
        if sub.is_empty() {
            continue;
        }
        let mut child_path = ns_path.to_vec();
        child_path.push(sub.name.clone());
        collect_collisions(sub, &child_path, root_type_names, by_module);
    }
}

fn collision_registry(
    module: &templates::Module,
    root_type_names: &BTreeSet<String>,
) -> CollisionRegistry {
    let mut by_module = BTreeMap::new();
    collect_collisions(module, &[], root_type_names, &mut by_module);
    CollisionRegistry { by_module }
}

/// Replace every boundary-delimited occurrence of `token` with `replacement`.
/// Both ends must fall on a non-identifier boundary so that, e.g., replacing
/// `ns.Foo` leaves `ns.FooBar` untouched.
fn replace_token(code: &str, token: &str, replacement: &str) -> String {
    let is_ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut output = String::with_capacity(code.len());
    let mut cursor = 0;

    for (index, _) in code.match_indices(token) {
        if index < cursor {
            continue;
        }
        let before_is_boundary = index == 0
            || code[..index]
                .chars()
                .next_back()
                .is_none_or(|c| !is_ident(c));
        let after_index = index + token.len();
        let after_is_boundary = code[after_index..]
            .chars()
            .next()
            .is_none_or(|c| !is_ident(c));
        if before_is_boundary && after_is_boundary {
            output.push_str(&code[cursor..index]);
            output.push_str(replacement);
            cursor = after_index;
        }
    }

    output.push_str(&code[cursor..]);
    output
}

/// Rewrite references to colliding types so they resolve to a single class.
///
/// Cross-namespace references are qualified with the disambiguated flat name
/// (`nomatches.IfConflictOnUpdate` -> `nomatches.NomatchesIfConflictOnUpdate`);
/// references to the current module's own colliding types are localized to the
/// bare flat name. A no-op when no collisions exist, so non-colliding schemas
/// generate byte-identical output.
fn apply_collision_rewrites(
    code: &str,
    ns_path: &[String],
    registry: &CollisionRegistry,
) -> String {
    let mut result = code.to_string();
    for (owner_ns, collisions) in &registry.by_module {
        if owner_ns.as_slice() == ns_path {
            continue;
        }
        let owner_qualified = module_qualified_name(owner_ns);
        for (leaf, flat) in collisions {
            let from = format!("{owner_qualified}.{leaf}");
            if result.contains(&from) {
                let to = format!("{owner_qualified}.{flat}");
                result = replace_token(&result, &from, &to);
            }
        }
    }
    localize_current_module_refs(&result, ns_path, &registry.for_module(ns_path))
}

fn module_aliases(module: &templates::Module, ns_path: &[String]) -> BTreeMap<String, String> {
    let flat_prefix = flat_namespace_prefix(ns_path);
    let mut aliases = BTreeMap::new();

    for mt in &module.types {
        let flat_names = extract_defined_python_names(&mt.rendered);
        // Heuristic: the "primary" flat name for this type is the
        // class whose name matches the rust leaf when both pass through
        // the same PascalCase pipeline. We prefer it for the Rust-leaf
        // alias below. If we can't identify a primary (e.g. variant
        // models that don't carry their own rust path), fall back to
        // emitting only the prefix-stripped alias.
        let rust_leaf = mt.rust_path.rsplit("::").next().unwrap_or("");
        let primary_flat_name = flat_names
            .iter()
            .find(|name| name.ends_with(&to_pascal_case(rust_leaf)))
            .cloned();

        for flat_name in &flat_names {
            // 1. Stripped form: drop the *full* namespace prefix so the
            //    namespace exposes the short ergonomic name. This is
            //    what `__all__` advertises.
            let stripped = if flat_name.starts_with(&flat_prefix) {
                flat_name[flat_prefix.len()..].to_string()
            } else {
                flat_name.clone()
            };
            if !stripped.is_empty() {
                aliases.insert(stripped, flat_name.clone());
            }
        }

        // 2. Rust-leaf form (e.g. `OrderInsertData = MyapiOrderInsertData`).
        //    `type_name_to_python_ref` generates field annotations as
        //    `<namespace>.<rust_leaf>`, so the namespace must also
        //    answer to that name or `model_rebuild()` raises
        //    AttributeError. Only emit when the leaf differs from the
        //    stripped form (otherwise we're duplicating an alias).
        if !rust_leaf.is_empty() {
            let leaf_pascal = improve_class_name_part(rust_leaf);
            if let Some(flat_name) = primary_flat_name {
                if !leaf_pascal.is_empty() && !aliases.contains_key(&leaf_pascal) {
                    aliases.insert(leaf_pascal, flat_name);
                }
            }
        }
    }

    aliases
}

fn collect_flat_imports_by_module(
    module: &templates::Module,
    ns_path: &[String],
    imports: &mut BTreeMap<Vec<String>, BTreeSet<String>>,
) {
    let mut names = BTreeSet::new();
    for mt in &module.types {
        names.extend(extract_defined_python_names(&mt.rendered));
    }
    if !names.is_empty() {
        imports.insert(ns_path.to_vec(), names);
    }

    for sub in module.submodules.values() {
        if sub.is_empty() {
            continue;
        }
        let mut child_path = ns_path.to_vec();
        child_path.push(sub.name.clone());
        collect_flat_imports_by_module(sub, &child_path, imports);
    }
}

fn module_import_path(ns_path: &[String]) -> String {
    ns_path
        .iter()
        .map(|segment| safe_python_module_segment(segment))
        .collect::<Vec<_>>()
        .join(".")
}

fn root_relative_prefix(depth: usize) -> String {
    ".".repeat(depth + 1)
}

fn root_module(ns_path: &[String]) -> String {
    safe_python_module_segment(&ns_path[0])
}

fn module_qualified_name(ns_path: &[String]) -> String {
    ns_path
        .iter()
        .map(|segment| safe_python_module_segment(segment))
        .collect::<Vec<_>>()
        .join(".")
}

fn contains_qualified_name(code: &str, name: &str) -> bool {
    let needle = format!("{name}.");
    code.match_indices(&needle).any(|(index, _)| {
        let before_is_boundary = index == 0
            || code[..index]
                .chars()
                .next_back()
                .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
        let after_index = index + needle.len();
        let after_is_boundary = code[after_index..]
            .chars()
            .next()
            .is_none_or(|c| c.is_ascii_alphabetic() || c == '_');
        before_is_boundary && after_is_boundary
    })
}

fn contains_bare_qualified_name(code: &str, name: &str) -> bool {
    let needle = format!("{name}.");
    code.match_indices(&needle).any(|(index, _)| {
        let previous = code[..index].chars().next_back();
        let before_is_boundary =
            previous.is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_' || c == '.'));
        let after_index = index + needle.len();
        let after_is_boundary = code[after_index..]
            .chars()
            .next()
            .is_none_or(|c| c.is_ascii_alphabetic() || c == '_');
        before_is_boundary && after_is_boundary
    })
}

fn strip_python_comments_and_strings(code: &str) -> String {
    let chars: Vec<char> = code.chars().collect();
    let mut stripped = String::with_capacity(code.len());
    let mut index = 0;

    while index < chars.len() {
        let ch = chars[index];
        if ch == '#' {
            stripped.push(' ');
            index += 1;
            while index < chars.len() && chars[index] != '\n' {
                stripped.push(' ');
                index += 1;
            }
        } else if ch == '\'' || ch == '"' {
            let quote = ch;
            let is_triple =
                index + 2 < chars.len() && chars[index + 1] == quote && chars[index + 2] == quote;
            if is_triple {
                stripped.push_str("   ");
                index += 3;
                while index < chars.len() {
                    if index + 2 < chars.len()
                        && chars[index] == quote
                        && chars[index + 1] == quote
                        && chars[index + 2] == quote
                    {
                        stripped.push_str("   ");
                        index += 3;
                        break;
                    }
                    stripped.push(if chars[index] == '\n' { '\n' } else { ' ' });
                    index += 1;
                }
            } else {
                stripped.push(' ');
                index += 1;
                let mut escaped = false;
                while index < chars.len() {
                    let current = chars[index];
                    stripped.push(if current == '\n' { '\n' } else { ' ' });
                    index += 1;
                    if escaped {
                        escaped = false;
                    } else if current == '\\' {
                        escaped = true;
                    } else if current == quote {
                        break;
                    }
                }
            }
        } else {
            stripped.push(ch);
            index += 1;
        }
    }

    stripped
}

/// Strip the current module's `<prefix>.` from references to its own types so
/// they read as bare local names. A colliding leaf is instead rewritten to its
/// disambiguated flat name (passed in `collisions`) rather than the bare leaf,
/// because the bare leaf is owned by the same-named root type imported via
/// `from .._types import ...`. With an empty `collisions` map this is a plain
/// prefix strip.
fn rewrite_module_prefix(
    code: &str,
    prefix: &str,
    collisions: &BTreeMap<String, String>,
) -> String {
    let needle = format!("{prefix}.");
    let mut output = String::with_capacity(code.len());
    let mut cursor = 0;

    for (index, _) in code.match_indices(&needle) {
        if index < cursor {
            continue;
        }
        let before_is_boundary = index == 0
            || code[..index]
                .chars()
                .next_back()
                .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
        let after_index = index + needle.len();
        let ident: String = code[after_index..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        let starts_identifier = ident
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_');

        if before_is_boundary && starts_identifier {
            output.push_str(&code[cursor..index]);
            match collisions.get(&ident) {
                Some(flat) => output.push_str(flat),
                None => output.push_str(&ident),
            }
            cursor = after_index + ident.len();
        }
    }

    output.push_str(&code[cursor..]);
    output
}

fn localize_current_module_refs(
    code: &str,
    ns_path: &[String],
    collisions: &BTreeMap<String, String>,
) -> String {
    if ns_path.is_empty() {
        return code.to_string();
    }

    rewrite_module_prefix(code, &module_qualified_name(ns_path), collisions)
}

fn module_rendered_code(module: &templates::Module) -> String {
    module
        .types
        .iter()
        .map(|mt| mt.rendered.as_str())
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn module_subtree_rendered_code(module: &templates::Module) -> String {
    let mut chunks = Vec::new();
    let rendered = module_rendered_code(module);
    if !rendered.is_empty() {
        chunks.push(rendered);
    }
    for sub in module.submodules.values().filter(|sub| !sub.is_empty()) {
        let rendered = module_subtree_rendered_code(sub);
        if !rendered.is_empty() {
            chunks.push(rendered);
        }
    }
    chunks.join("\n\n")
}

fn ordered_child_modules(
    module: &templates::Module,
    ns_path: &[String],
) -> anyhow::Result<Vec<String>> {
    let children: Vec<(&templates::Module, String)> = module
        .submodules
        .values()
        .filter(|sub| !sub.is_empty())
        .map(|sub| (sub, safe_python_module_segment(&sub.name)))
        .collect();
    let child_names: Vec<String> = children.iter().map(|(_, name)| name.clone()).collect();

    let mut deps: HashMap<String, Vec<String>> = HashMap::new();
    for (child, child_name) in &children {
        let rendered_code = strip_python_comments_and_strings(&module_subtree_rendered_code(child));
        for sibling_name in &child_names {
            if sibling_name == child_name {
                continue;
            }
            let mut sibling_path = ns_path.to_vec();
            sibling_path.push(sibling_name.clone());
            let sibling_qualified_name = module_qualified_name(&sibling_path);
            let references_sibling = if ns_path.is_empty() {
                contains_bare_qualified_name(&rendered_code, &sibling_qualified_name)
            } else {
                contains_qualified_name(&rendered_code, &sibling_qualified_name)
            };
            if references_sibling {
                deps.entry(child_name.clone())
                    .or_default()
                    .push(sibling_name.clone());
            }
        }
    }

    fn has_cycle(
        name: &str,
        deps: &HashMap<String, Vec<String>>,
        visited: &mut HashSet<String>,
        stack: &mut Vec<String>,
    ) -> bool {
        if visited.contains(name) {
            return false;
        }
        if stack.iter().any(|stacked| stacked == name) {
            return true;
        }

        stack.push(name.to_string());
        let cycle = deps.get(name).is_some_and(|child_deps| {
            child_deps
                .iter()
                .any(|dep| has_cycle(dep, deps, visited, stack))
        });
        stack.pop();
        visited.insert(name.to_string());
        cycle
    }

    let mut cycle_visited = HashSet::new();
    let mut cycle_stack = Vec::new();
    for child_name in &child_names {
        if has_cycle(child_name, &deps, &mut cycle_visited, &mut cycle_stack) {
            return Ok(child_names);
        }
    }

    fn visit(
        name: &str,
        deps: &HashMap<String, Vec<String>>,
        visited: &mut HashSet<String>,
        stack: &mut Vec<String>,
        ordered: &mut Vec<String>,
    ) -> anyhow::Result<()> {
        if visited.contains(name) {
            return Ok(());
        }
        if let Some(start) = stack.iter().position(|stacked| stacked == name) {
            let mut cycle = stack[start..].to_vec();
            cycle.push(name.to_string());
            anyhow::bail!(
                "Python submodule import cycle while ordering generated package imports: {}",
                cycle.join(" -> ")
            );
        }

        stack.push(name.to_string());
        if let Some(child_deps) = deps.get(name) {
            for dep in child_deps {
                visit(dep, deps, visited, stack, ordered)?;
            }
        }
        stack.pop();

        visited.insert(name.to_string());
        ordered.push(name.to_string());
        Ok(())
    }

    let mut visited = HashSet::new();
    let mut ordered = Vec::with_capacity(child_names.len());
    let mut stack = Vec::new();
    for child_name in &child_names {
        visit(child_name, &deps, &mut visited, &mut stack, &mut ordered)?;
    }

    Ok(ordered)
}

fn referenced_namespace_roots(
    generation: &PythonGeneration,
    rendered_code: &str,
) -> BTreeSet<String> {
    generation
        .module_tree
        .submodules
        .values()
        .filter(|sub| !sub.is_empty())
        .map(|sub| safe_python_module_segment(&sub.name))
        .filter(|root| contains_qualified_name(rendered_code, root))
        .collect()
}

/// The path of every module in `module`'s tree that holds types, such as
/// `["myapi", "model"]`, each segment a safe Python module name.
fn type_module_paths(module: &templates::Module, prefix: &[String], paths: &mut Vec<Vec<String>>) {
    for sub in module.submodules.values().filter(|sub| !sub.is_empty()) {
        let mut path = prefix.to_vec();
        path.push(safe_python_module_segment(&sub.name));
        paths.push(path.clone());
        type_module_paths(sub, &path, paths);
    }
}

/// Binds the namespaces a module's annotations name, such as `myapi.model`
/// in `kind: myapi.model.Kind`.
///
/// At runtime, the module takes each namespace from `sys.modules`, since a
/// package may still be importing. A type checker can't follow that, and
/// would read every such annotation as `Any`, so for it the module imports
/// each namespace it names instead.
fn render_namespace_bindings(
    generation: &PythonGeneration,
    module: &templates::Module,
    ns_path: &[String],
) -> String {
    if ns_path.is_empty() {
        return String::new();
    }

    let rendered_code = module_rendered_code(module);
    let current_module = module_qualified_name(ns_path);
    let references_current_module = contains_qualified_name(&rendered_code, &current_module);
    let references_current_root =
        ns_path.len() > 1 && contains_qualified_name(&rendered_code, &root_module(ns_path));

    if !references_current_module && !references_current_root {
        return String::new();
    }

    let root = root_module(ns_path);
    let sys_import = if root == "sys" {
        "import sys as _reflectapi_sys"
    } else {
        "import sys"
    };
    let sys_module = if root == "sys" {
        "_reflectapi_sys"
    } else {
        "sys"
    };

    let prefix = root_relative_prefix(ns_path.len());
    let mut lines = Vec::new();
    lines.push(sys_import.to_string());
    lines.push("from typing import TYPE_CHECKING".to_string());
    if ns_path.len() > 1 {
        lines.push(format!("from {prefix} import {root}"));
    }

    lines.push("if TYPE_CHECKING:".to_string());
    if ns_path.len() == 1 {
        lines.push(format!("    from {prefix} import {root}"));
    }
    let mut paths = Vec::new();
    type_module_paths(&generation.module_tree, &[], &mut paths);
    let named_paths = paths
        .iter()
        .filter(|path| path.len() > 1)
        .filter(|path| contains_qualified_name(&rendered_code, &path.join(".")));
    for (index, path) in named_paths.enumerate() {
        let (leaf, parent) = path.split_last().unwrap();
        lines.push(format!(
            "    from {prefix}{} import {leaf} as _reflectapi_namespace_{index}",
            parent.join(".")
        ));
    }
    if lines.last().is_some_and(|line| line == "if TYPE_CHECKING:") {
        lines.push("    pass".to_string());
    }

    lines.push("else:".to_string());
    if ns_path.len() > 2 {
        // During package import, Python may not have attached partially-loaded
        // intermediate packages to the root module yet.
        for depth in 2..ns_path.len() {
            let parent_module = module_qualified_name(&ns_path[..depth]);
            let split_count = ns_path.len() - depth;
            lines.push(format!(
                "    {parent_module} = {sys_module}.modules[__name__.rsplit(\".\", {split_count})[0]]"
            ));
        }
    }
    lines.push(format!(
        "    {current_module} = {sys_module}.modules[__name__]"
    ));

    lines.join("\n")
}

fn render_deferred_namespace_imports(
    generation: &PythonGeneration,
    module: &templates::Module,
    ns_path: &[String],
) -> String {
    if ns_path.is_empty() {
        return String::new();
    }

    let rendered_code = module_rendered_code(module);
    let current_root = root_module(ns_path);
    let referenced_roots: Vec<String> = referenced_namespace_roots(generation, &rendered_code)
        .into_iter()
        .filter(|root| root != &current_root)
        .collect();

    if referenced_roots.is_empty() {
        return String::new();
    }

    format!(
        "from {} import {}",
        root_relative_prefix(ns_path.len()),
        referenced_roots.join(", ")
    )
}

fn deferred_namespace_names(
    generation: &PythonGeneration,
    module: &templates::Module,
    ns_path: &[String],
) -> BTreeSet<String> {
    if ns_path.is_empty() {
        return BTreeSet::new();
    }

    let rendered_code = module_rendered_code(module);
    let current_root = root_module(ns_path);
    let mut names: BTreeSet<String> = referenced_namespace_roots(generation, &rendered_code)
        .into_iter()
        .filter(|root| root != &current_root)
        .collect();

    names.extend(
        module
            .submodules
            .values()
            .filter(|sub| !sub.is_empty())
            .map(|sub| safe_python_module_segment(&sub.name))
            .filter(|child| contains_qualified_name(&rendered_code, child)),
    );

    names
}

fn deferred_root_namespace_names(
    generation: &PythonGeneration,
    module: &templates::Module,
    ns_path: &[String],
) -> BTreeSet<String> {
    if ns_path.len() <= 1 {
        return BTreeSet::new();
    }

    let rendered_code = module_rendered_code(module);
    let current_child = ns_path
        .get(1)
        .map(|segment| safe_python_module_segment(segment));
    let root_name = root_module(ns_path);
    let Some(root) = generation.module_tree.submodules.get(&ns_path[0]) else {
        return BTreeSet::new();
    };

    // Same-root sibling references such as `myapi.model.Input` need a
    // placeholder on `myapi` until the real sibling package is imported.
    root.submodules
        .values()
        .filter(|sub| !sub.is_empty())
        .map(|sub| safe_python_module_segment(&sub.name))
        .filter(|child| Some(child) != current_child.as_ref())
        .filter(|child| contains_qualified_name(&rendered_code, &format!("{root_name}.{child}")))
        .collect()
}

fn render_deferred_namespace_placeholders(
    generation: &PythonGeneration,
    module: &templates::Module,
    ns_path: &[String],
) -> String {
    let names = deferred_namespace_names(generation, module, ns_path);
    let root_names = deferred_root_namespace_names(generation, module, ns_path);
    if names.is_empty() && root_names.is_empty() {
        return String::new();
    }

    let mut lines = vec![
        "class _ReflectapiDeferredNamespace:".to_string(),
        "    def __getattr__(self, name: str) -> Any:".to_string(),
        "        raise NameError(name)".to_string(),
    ];
    lines.extend(
        names
            .into_iter()
            .map(|name| format!("{name} = _ReflectapiDeferredNamespace()")),
    );
    let root_name = root_module(ns_path);
    lines.extend(
        root_names.into_iter().map(|name| {
            format!(
                "if not hasattr({root_name}, \"{name}\"):\n    {root_name}.{name} = _ReflectapiDeferredNamespace()"
            )
        }),
    );
    // These placeholders are needed while Python imports partially initialized
    // namespace packages. Static checkers should see the real imports emitted
    // later in the module, so the placeholders must be runtime-only.
    let body = lines
        .join("\n")
        .lines()
        .map(|line| format!("    {line}"))
        .collect::<Vec<_>>()
        .join("\n");
    format!("from typing import TYPE_CHECKING\n\nif not TYPE_CHECKING:\n{body}")
}

fn render_root_type_namespace_bindings(
    generation: &PythonGeneration,
    rendered_code: &str,
) -> String {
    let referenced_roots: Vec<String> = generation
        .module_tree
        .submodules
        .values()
        .filter(|sub| !sub.is_empty())
        .map(|sub| safe_python_module_segment(&sub.name))
        .filter(|root| contains_qualified_name(rendered_code, root))
        .collect();

    if referenced_roots.is_empty() {
        return String::new();
    }

    format!(
        "from typing import TYPE_CHECKING\n\nif TYPE_CHECKING:\n    from . import {}",
        referenced_roots.join(", ")
    )
}

fn relative_module_import_path(ns_path: &[String]) -> String {
    format!(".{}", module_import_path(ns_path))
}

fn module_file_path(ns_path: &[String]) -> String {
    let mut path = ns_path
        .iter()
        .map(|segment| safe_python_module_segment(segment))
        .collect::<Vec<_>>()
        .join("/");
    if !path.is_empty() {
        path.push('/');
    }
    path.push_str("__init__.py");
    path
}

fn render_python_file(config: &Config, code: String) -> anyhow::Result<String> {
    if config.format {
        format_python_code(&code)
    } else {
        Ok(basic_python_format(&code))
    }
}

fn render_module_file(
    generation: &PythonGeneration,
    module: &templates::Module,
    ns_path: &[String],
    root_type_names: &BTreeSet<String>,
    registry: &CollisionRegistry,
    config: &Config,
) -> anyhow::Result<String> {
    let mut parts = vec![generation.preamble.clone()];

    let namespace_bindings = render_namespace_bindings(generation, module, ns_path);
    if !namespace_bindings.is_empty() {
        parts.push(namespace_bindings);
    }

    parts.push(render_external_type_aliases());

    if !root_type_names.is_empty() {
        parts.push(format!(
            "from {}_types import {}",
            root_relative_prefix(ns_path.len()),
            root_type_names
                .iter()
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }

    let deferred_namespace_placeholders =
        render_deferred_namespace_placeholders(generation, module, ns_path);
    if !deferred_namespace_placeholders.is_empty() {
        parts.push(deferred_namespace_placeholders);
    }

    let current_collisions = registry.for_module(ns_path);

    let mut body = String::new();
    for mt in &module.types {
        body.push_str(&apply_collision_rewrites(&mt.rendered, ns_path, registry));
        body.push('\n');
    }

    let mut aliases = module_aliases(module, ns_path);
    // Drop bare aliases whose name collides with a same-named root type
    // imported into this module: binding the short name to a different local
    // class would shadow that import (#161). The local class stays reachable
    // under its disambiguated flat name.
    aliases.retain(|leaf, _| !current_collisions.contains_key(leaf));
    if !aliases.is_empty() {
        if !body.trim().is_empty() {
            body.push('\n');
        }
        body.push_str("# Public aliases for this module\n");
        for (leaf, flat_name) in &aliases {
            if leaf != flat_name {
                body.push_str(&format!("{leaf} = {flat_name}\n"));
            }
        }
    }

    let deferred_namespace_imports = render_deferred_namespace_imports(generation, module, ns_path);
    if !deferred_namespace_imports.is_empty() {
        if !body.trim().is_empty() {
            body.push('\n');
        }
        body.push_str(&deferred_namespace_imports);
        body.push('\n');
    }

    let child_modules = ordered_child_modules(module, ns_path)?;
    if !child_modules.is_empty() {
        if !body.trim().is_empty() {
            body.push('\n');
        }
        for child in &child_modules {
            body.push_str(&format!("from . import {child}\n"));
        }
    }

    let mut all_names: BTreeSet<String> = aliases.into_keys().collect();
    for mt in &module.types {
        all_names.extend(extract_defined_python_names(&mt.rendered));
    }
    all_names.extend(child_modules);
    if !all_names.is_empty() {
        body.push_str(&format!(
            "\n__all__ = {:?}\n",
            all_names.into_iter().collect::<Vec<_>>()
        ));
    }

    if !body.trim().is_empty() {
        parts.push(body);
    }

    render_python_file(config, parts.join("\n\n"))
}

fn render_package_module_files(
    generation: &PythonGeneration,
    module: &templates::Module,
    ns_path: &[String],
    root_type_names: &BTreeSet<String>,
    registry: &CollisionRegistry,
    config: &Config,
    files: &mut BTreeMap<String, String>,
) -> anyhow::Result<()> {
    if !ns_path.is_empty() {
        let path = module_file_path(ns_path);
        let previous = files.insert(
            path.clone(),
            render_module_file(
                generation,
                module,
                ns_path,
                root_type_names,
                registry,
                config,
            )?,
        );
        anyhow::ensure!(
            previous.is_none(),
            "Python module path collision while generating {path:?}"
        );
    }

    for sub in module.submodules.values() {
        if sub.is_empty() {
            continue;
        }
        let mut child_path = ns_path.to_vec();
        child_path.push(sub.name.clone());
        render_package_module_files(
            generation,
            sub,
            &child_path,
            root_type_names,
            registry,
            config,
            files,
        )?;
    }

    Ok(())
}

fn render_rebuild_file(
    generation: &PythonGeneration,
    root_type_names: &BTreeSet<String>,
    flat_imports: &BTreeMap<Vec<String>, BTreeSet<String>>,
    config: &Config,
) -> anyhow::Result<String> {
    let mut lines = vec![templates::FileHeader {
        schema_name: generation.schema_name.clone(),
        schema_description: generation.schema_description.clone(),
    }
    .render()];

    for (ns_path, names) in flat_imports {
        if ns_path.is_empty() {
            continue;
        }
        lines.push(format!("from . import {}", root_module(ns_path)));
        lines.push(format!(
            "from {} import {}",
            relative_module_import_path(ns_path),
            names.iter().cloned().collect::<Vec<_>>().join(", ")
        ));
    }

    if !root_type_names.is_empty() {
        lines.push("from . import _types".to_string());
        lines.push(format!(
            "from ._types import {}",
            root_type_names
                .iter()
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }

    let mut body = String::new();
    body.push_str("def rebuild_models() -> None:\n");
    if generation.rebuild_models.is_empty() {
        body.push_str("    return\n");
    } else {
        // Every namespace module needs every *top-level* namespace
        // bound as a global so forward-reference annotations like
        // `auth.AuthError` resolve from inside (say) `upload.py`.
        // Binding only each namespace's own root would handle paths
        // like `myapi.model.X` (one shared root) but not the more
        // common case where namespaces are siblings under the
        // package and a type in one references a type in another.
        let top_level_namespaces: BTreeSet<String> = flat_imports
            .keys()
            .filter_map(|p| p.first().cloned())
            .map(|s| safe_python_module_segment(&s))
            .collect();
        for ns_path in flat_imports.keys().filter(|path| !path.is_empty()) {
            let module = module_import_path(ns_path);
            for top in &top_level_namespaces {
                body.push_str(&format!("    {module}.{top} = {top}\n"));
            }
        }
        if !root_type_names.is_empty() {
            for root in generation
                .module_tree
                .submodules
                .values()
                .filter(|sub| !sub.is_empty())
                .map(|sub| safe_python_module_segment(&sub.name))
            {
                body.push_str(&format!("    _types.{root} = {root}\n"));
            }
        }
        // Run `model_rebuild()` against every generated model and
        // collect every failure into one structured report. The old
        // shape (`try: model_rebuild() except: pass`) silently
        // swallowed dangling-annotation bugs at import time — they
        // surfaced much later as `AttributeError: module has no
        // attribute X` when a user tried to construct a model. By
        // raising here we catch the whole class of "codegen emitted a
        // dangling reference" bugs the moment the package loads,
        // making CI smoke tests like `python -c 'import api_client'`
        // genuinely informative.
        body.push_str("    errors: list[str] = []\n");
        body.push_str("    for _model in [\n");
        for model in &generation.rebuild_models {
            body.push_str(&format!("        {model},\n"));
        }
        body.push_str("    ]:\n");
        // Some rendered types are Python enums (or other non-Pydantic
        // classes) — they don't have `model_rebuild()` and don't need
        // one. Skip them without flagging an error.
        body.push_str("        if not hasattr(_model, \"model_rebuild\"):\n");
        body.push_str("            continue\n");
        body.push_str("        try:\n");
        body.push_str("            _model.model_rebuild()\n");
        body.push_str("        except Exception as exc:\n");
        body.push_str(
            "            errors.append(f\"  - {_model.__name__}: {type(exc).__name__}: {exc}\")\n",
        );
        body.push_str("    if errors:\n");
        body.push_str(
            "        raise RuntimeError(\n            \
             \"reflectapi: failed to rebuild \" + str(len(errors)) + \
             \" generated model(s). This usually means the codegen \
             emitted an annotation pointing at a symbol that was never \
             defined (a dangling type reference). Fix the codegen \
             rather than catching this error.\\n\" + \"\\n\".join(errors)\n        )\n",
        );
    }
    lines.push(body);

    render_python_file(config, lines.join("\n\n"))
}

fn render_client_file(
    generation: &PythonGeneration,
    root_type_names: &BTreeSet<String>,
    registry: &CollisionRegistry,
    config: &Config,
) -> anyhow::Result<String> {
    let mut parts = vec![generation.client_preamble.clone()];

    for root in ordered_child_modules(&generation.module_tree, &[])? {
        parts.push(format!("from . import {root}"));
    }

    if !root_type_names.is_empty() {
        parts.push(format!(
            "from ._types import {}",
            root_type_names
                .iter()
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }

    parts.push(
        "from ._rebuild import rebuild_models as _rebuild_models\n\n_rebuild_models()".to_string(),
    );
    parts.push(apply_collision_rewrites(
        &generation.client_code,
        &[],
        registry,
    ));
    render_python_file(config, parts.join("\n\n"))
}

fn render_generated_facade(
    generation: &PythonGeneration,
    flat_imports: &BTreeMap<Vec<String>, BTreeSet<String>>,
    root_type_names: &BTreeSet<String>,
    config: &Config,
) -> anyhow::Result<String> {
    let mut lines = vec![
        templates::FileHeader {
            schema_name: generation.schema_name.clone(),
            schema_description: generation.schema_description.clone(),
        }
        .render(),
        "from ._client import AsyncClient".to_string(),
    ];

    if config.generate_sync {
        lines.push("from ._client import Client".to_string());
    }

    let mut all_names = BTreeSet::new();
    all_names.insert("AsyncClient".to_string());
    if config.generate_sync {
        all_names.insert("Client".to_string());
    }

    for (ns_path, names) in flat_imports {
        if ns_path.is_empty() {
            continue;
        }
        lines.push(format!("from . import {}", root_module(ns_path)));
        lines.push(format!(
            "from {} import {}",
            relative_module_import_path(ns_path),
            names.iter().cloned().collect::<Vec<_>>().join(", ")
        ));
        all_names.extend(names.iter().cloned());
    }

    if !root_type_names.is_empty() {
        lines.push(format!(
            "from ._types import {}",
            root_type_names
                .iter()
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        ));
        all_names.extend(root_type_names.iter().cloned());
    }

    lines.push("from ._rebuild import rebuild_models as _rebuild_models".to_string());
    lines.push("_rebuild_models()".to_string());
    lines.push(format!(
        "__all__ = {:?}",
        all_names.into_iter().collect::<Vec<_>>()
    ));

    render_python_file(config, lines.join("\n\n"))
}

fn render_root_init_py(generation: &PythonGeneration, config: &Config) -> anyhow::Result<String> {
    let mut imports = vec!["AsyncClient".to_string()];
    if config.generate_sync {
        imports.push("Client".to_string());
    }

    let mut lines = vec![
        templates::header_docstring(&generation.schema_name, &generation.schema_description),
        format!("from ._client import {}", imports.join(", ")),
    ];

    for root in ordered_child_modules(&generation.module_tree, &[])? {
        lines.push(format!("from . import {root}"));
        imports.push(root);
    }

    lines.push("from ._rebuild import rebuild_models as _rebuild_models".to_string());
    lines.push("_rebuild_models()".to_string());
    lines.push(format!("__all__ = {imports:?}"));

    render_python_file(config, lines.join("\n\n"))
}

fn render_package_files(
    generation: PythonGeneration,
    config: &Config,
) -> anyhow::Result<BTreeMap<String, String>> {
    let mut files = BTreeMap::new();
    let mut flat_imports = BTreeMap::new();
    collect_flat_imports_by_module(&generation.module_tree, &[], &mut flat_imports);

    let root_key = Vec::<String>::new();
    let root_type_names = flat_imports.remove(&root_key).unwrap_or_default();

    // Resolve namespace/root leaf-name collisions to a single class per logical
    // type (#161). Empty for schemas without such collisions, leaving output
    // byte-identical.
    let registry = collision_registry(&generation.module_tree, &root_type_names);

    if !root_type_names.is_empty() {
        let root_types_code = generation
            .module_tree
            .types
            .iter()
            .map(|mt| mt.rendered.as_str())
            .collect::<Vec<_>>()
            .join("\n\n");
        let root_namespace_bindings =
            render_root_type_namespace_bindings(&generation, &root_types_code);
        let mut root_type_parts = vec![generation.preamble.clone()];
        if !root_namespace_bindings.is_empty() {
            root_type_parts.push(root_namespace_bindings);
        }
        root_type_parts.push(render_external_type_aliases());
        root_type_parts.push(apply_collision_rewrites(&root_types_code, &[], &registry));
        files.insert(
            "_types.py".to_string(),
            render_python_file(config, root_type_parts.join("\n\n"))?,
        );
    }

    render_package_module_files(
        &generation,
        &generation.module_tree,
        &[],
        &root_type_names,
        &registry,
        config,
        &mut files,
    )?;

    files.insert(
        "_client.py".to_string(),
        render_client_file(&generation, &root_type_names, &registry, config)?,
    );
    files.insert(
        "_rebuild.py".to_string(),
        render_rebuild_file(&generation, &root_type_names, &flat_imports, config)?,
    );
    files.insert(
        "generated.py".to_string(),
        render_generated_facade(&generation, &flat_imports, &root_type_names, config)?,
    );
    files.insert(
        "__init__.py".to_string(),
        render_root_init_py(&generation, config)?,
    );

    // PEP 561: without the marker, type checkers read an installed client as untyped.
    files.insert("py.typed".to_string(), String::new());

    if let Some(testing_code) = &generation.testing_code {
        files.insert(
            "testing.py".to_string(),
            render_python_file(
                config,
                [generation.preamble.clone(), testing_code.clone()].join("\n\n"),
            )?,
        );
    }

    Ok(files)
}

/// Rename type parameters in the schema to avoid TypeVar/class name collisions.
///
/// When a Rust type parameter (e.g., `Identity`) has the same name as a
/// top-level type, the Python codegen would produce both a TypeVar and a
/// class with the same name, causing the class to shadow the TypeVar.
///
/// This function renames the parameters in-place in the schema's type
/// definitions and updates all type references that point to those
/// parameters, so all downstream rendering automatically uses the safe names.
fn rename_type_params_in_schema(schema: &mut Schema, rename_map: &BTreeMap<String, String>) {
    // Process both input_types and output_types since consolidate_types()
    // keeps non-conflicting types in their original typespace.
    let input_type_names: Vec<String> = schema
        .input_types
        .types()
        .map(|t| t.name().to_string())
        .collect();
    for type_name in input_type_names {
        if let Some(type_def) = schema.input_types.get_type_mut(&type_name) {
            rename_type_params_in_type(type_def, rename_map);
        }
    }

    let output_type_names: Vec<String> = schema
        .output_types
        .types()
        .map(|t| t.name().to_string())
        .collect();
    for type_name in output_type_names {
        if let Some(type_def) = schema.output_types.get_type_mut(&type_name) {
            rename_type_params_in_type(type_def, rename_map);
        }
    }
}

/// Rename type parameters within a single type definition.
fn rename_type_params_in_type(
    type_def: &mut reflectapi_schema::Type,
    rename_map: &BTreeMap<String, String>,
) {
    match type_def {
        reflectapi_schema::Type::Struct(s) => {
            // Check if this struct has any parameters that need renaming
            let has_renames = s
                .parameters
                .iter()
                .any(|p| rename_map.contains_key(&p.name));
            if !has_renames {
                return;
            }
            // Rename parameters
            for param in &mut s.parameters {
                if let Some(new_name) = rename_map.get(&param.name) {
                    param.name = new_name.clone();
                }
            }
            // Rename type references in fields
            match &mut s.fields {
                reflectapi_schema::Fields::Named(fields)
                | reflectapi_schema::Fields::Unnamed(fields) => {
                    for field in fields {
                        rename_type_ref(&mut field.type_ref, rename_map);
                    }
                }
                reflectapi_schema::Fields::None => {}
            }
        }
        reflectapi_schema::Type::Enum(e) => {
            let has_renames = e
                .parameters
                .iter()
                .any(|p| rename_map.contains_key(&p.name));
            if !has_renames {
                return;
            }
            for param in &mut e.parameters {
                if let Some(new_name) = rename_map.get(&param.name) {
                    param.name = new_name.clone();
                }
            }
            for variant in &mut e.variants {
                match &mut variant.fields {
                    reflectapi_schema::Fields::Named(fields)
                    | reflectapi_schema::Fields::Unnamed(fields) => {
                        for field in fields {
                            rename_type_ref(&mut field.type_ref, rename_map);
                        }
                    }
                    reflectapi_schema::Fields::None => {}
                }
            }
        }
        reflectapi_schema::Type::Primitive(p) => {
            let has_renames = p
                .parameters
                .iter()
                .any(|pp| rename_map.contains_key(&pp.name));
            if !has_renames {
                return;
            }
            for param in &mut p.parameters {
                if let Some(new_name) = rename_map.get(&param.name) {
                    param.name = new_name.clone();
                }
            }
            if let Some(fallback) = &mut p.fallback {
                rename_type_ref(fallback, rename_map);
            }
        }
    }
}

/// Recursively rename type parameter references in a TypeReference tree.
///
/// Only renames bare references (no generic arguments) that match the rename
/// map, since type parameters are always leaf references with no arguments.
/// A reference like `Identity` with arguments would be a concrete type
/// instantiation, not a type parameter usage.
fn rename_type_ref(type_ref: &mut TypeReference, rename_map: &BTreeMap<String, String>) {
    // Only rename bare names (no arguments) — these are type parameter usages.
    // References with arguments are concrete type instantiations (e.g., Vec<T>).
    if type_ref.arguments.is_empty() {
        if let Some(new_name) = rename_map.get(&type_ref.name) {
            type_ref.name = new_name.clone();
        }
    }
    for arg in type_ref
        .arguments
        .iter_mut()
        .filter_map(TypeArgument::as_type_mut)
    {
        rename_type_ref(arg, rename_map);
    }
}

/// Check if a type name looks like a generic type variable
fn is_probable_typevar(name: &str) -> bool {
    // Likely a TypeVar if it's a bare identifier not present in schema and starts with uppercase
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_uppercase())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Infer generic parameters used by a struct. Prefer explicit schema parameters,
/// but also fall back to scanning field type references for known TypeVars.
fn infer_struct_generic_params(
    struct_def: &reflectapi_schema::Struct,
    _schema: &Schema,
) -> Vec<String> {
    // If the struct declares parameters explicitly, use them
    let explicit: Vec<String> = struct_def.parameters().map(|p| p.name.clone()).collect();
    if !explicit.is_empty() {
        return explicit;
    }

    use std::collections::HashSet;

    // Collect generic-looking symbols that actually appear in this struct's fields
    let mut used: HashSet<String> = HashSet::new();

    for field in struct_def.fields.iter() {
        collect_generic_type_vars(&field.type_ref, &mut used);
    }

    // Convert to sorted list for deterministic output
    let mut result: Vec<String> = used.into_iter().collect();
    result.sort();
    result
}

/// Infer generic parameters used by an enum. Prefer explicit schema parameters,
/// but also fall back to scanning variant field type references for known TypeVars.
fn infer_enum_generic_params(enum_def: &reflectapi_schema::Enum, schema: &Schema) -> Vec<String> {
    // If the enum declares parameters explicitly, use them
    let explicit: Vec<String> = enum_def.parameters().map(|p| p.name.clone()).collect();
    if !explicit.is_empty() {
        return explicit;
    }

    use reflectapi_schema::{Fields, TypeReference};
    use std::collections::HashSet;

    // Collect generic-looking symbols that actually appear in this enum's variant fields
    let mut used: HashSet<String> = HashSet::new();

    fn visit_typevars(tr: &TypeReference, schema: &Schema, out: &mut HashSet<String>) {
        if schema.get_type(&tr.name).is_none()
            && tr.arguments.is_empty()
            && is_probable_typevar(&tr.name)
        {
            out.insert(tr.name.clone());
        }
        for arg in tr.type_arguments() {
            visit_typevars(arg, schema, out);
        }
    }

    for variant in &enum_def.variants {
        match &variant.fields {
            Fields::Named(fields) => {
                for f in fields {
                    visit_typevars(&f.type_ref, schema, &mut used);
                }
            }
            Fields::Unnamed(fields) => {
                for f in fields {
                    visit_typevars(&f.type_ref, schema, &mut used);
                }
            }
            Fields::None => {}
        }
    }

    let mut result: Vec<String> = used.into_iter().collect();
    result.sort();
    result
}

fn render_type(
    type_def: &Type,
    schema: &Schema,
    implemented_types: &BTreeMap<String, String>,
    class_names: &BTreeMap<String, String>,
    used_type_vars: &mut BTreeSet<String>,
) -> anyhow::Result<String> {
    match type_def {
        Type::Struct(s) => render_struct(s, schema, implemented_types, class_names, used_type_vars),
        Type::Enum(e) => render_enum(e, schema, implemented_types, class_names, used_type_vars),
        Type::Primitive(_p) => {
            // Primitive types are handled by implemented_types mapping
            Ok(String::new()) // This shouldn't be reached normally
        }
    }
}

/// The model fields a flattened field expands to: the keys of its type,
/// through nested flattened structs, with a flattened enum kept as one typed
/// field. The structure is the shared [`schema_codegen::Layout`].
fn collect_flattened_fields(
    field: &reflectapi_schema::Field,
    schema: &Schema,
    direction: schema_codegen::Direction,
    implemented_types: &BTreeMap<String, String>,
    class_names: &BTreeMap<String, String>,
    active_generics: &[String],
    used_type_vars: &mut BTreeSet<String>,
) -> anyhow::Result<Vec<templates::Field>> {
    let lookup = |name: &str| schema.get_type(name);
    let group = schema_codegen::FlattenedGroup::of(field, &lookup);
    let mut collected_fields = Vec::new();
    collect_group_fields(
        &group,
        !group.optional,
        0,
        schema,
        direction,
        implemented_types,
        class_names,
        active_generics,
        used_type_vars,
        &mut collected_fields,
    )?;
    Ok(collected_fields)
}

/// `parent_required` is false inside an optional group: its keys are absent
/// whenever the group is.
#[allow(clippy::too_many_arguments)]
fn collect_group_fields(
    group: &schema_codegen::FlattenedGroup,
    parent_required: bool,
    depth: usize,
    schema: &Schema,
    direction: schema_codegen::Direction,
    implemented_types: &BTreeMap<String, String>,
    class_names: &BTreeMap<String, String>,
    active_generics: &[String],
    used_type_vars: &mut BTreeSet<String>,
    collected_fields: &mut Vec<templates::Field>,
) -> anyhow::Result<()> {
    use schema_codegen::{Layout, Member, Opaque};
    let type_ref = &group.field.type_ref;
    match &group.layout {
        Layout::Struct(layout) => {
            for member in &layout.members {
                match member {
                    Member::Key(field) => collected_fields.push(make_flattened_field(
                        field,
                        schema,
                        direction,
                        implemented_types,
                        class_names,
                        active_generics,
                        parent_required,
                        depth,
                        used_type_vars,
                    )?),
                    Member::Flattened(nested) => collect_group_fields(
                        nested,
                        parent_required && !nested.optional,
                        depth + 1,
                        schema,
                        direction,
                        implemented_types,
                        class_names,
                        active_generics,
                        used_type_vars,
                        collected_fields,
                    )?,
                }
            }
        }
        // Pydantic can't flatten a union, so a flattened enum is a typed field.
        Layout::InternallyTagged { enm, .. }
        | Layout::AdjacentlyTagged { enm, .. }
        | Layout::Unknown(Opaque::Enum(enm)) => collect_flattened_enum_fields(
            enm,
            type_ref,
            schema,
            direction,
            implemented_types,
            class_names,
            active_generics,
            parent_required,
            used_type_vars,
            collected_fields,
            Some(group.field.name()),
        )?,
        Layout::Unknown(Opaque::TooDeep) => collected_fields.push(templates::Field {
            name: format!("# Max flattening depth reached for type {}", type_ref.name),
            type_annotation: "Any".to_string(),
            description: Some("Maximum flattening depth exceeded".to_string()),
            deprecation_note: None,
            optional: true,
            default_value: Some("None".to_string()),
            alias: None,

            is_partial: false,

            reject_null: false,
        }),
        // A unit type such as `()` flattens to no keys.
        Layout::Unknown(Opaque::Primitive(name)) if name == crate::wire::layout::UNIT => {}
        Layout::Unknown(Opaque::Primitive(name)) => anyhow::bail!(
            "python codegen: cannot flatten primitive type '{name}' \
             (only structs, internally-tagged enums, and unit types \
             are valid flatten targets)",
        ),
        // After monomorphization a flatten target is always in the schema.
        // Bail rather than silently drop the inner type's fields.
        Layout::Unknown(Opaque::Unresolved(name)) => anyhow::bail!(
            "python codegen: cannot resolve flatten target '{name}'. \
             If this is a generic parameter, monomorphization should \
             have replaced it; this is a codegen bug.",
        ),
        Layout::Unknown(Opaque::Unsupported) => anyhow::bail!(
            "python codegen: cannot flatten '{}' into a model: only structs \
             with named fields, enums, and unit types are supported",
            type_ref.name,
        ),
    }
    Ok(())
}

/// Create a single flattened field entry from a struct field
#[allow(clippy::too_many_arguments)]
fn make_flattened_field(
    field: &reflectapi_schema::Field,
    schema: &Schema,
    direction: schema_codegen::Direction,
    implemented_types: &BTreeMap<String, String>,
    class_names: &BTreeMap<String, String>,
    active_generics: &[String],
    parent_required: bool,
    depth: usize,
    used_type_vars: &mut BTreeSet<String>,
) -> anyhow::Result<templates::Field> {
    let field_type = type_ref_to_python_type(
        &field.type_ref,
        schema,
        implemented_types,
        class_names,
        active_generics,
        used_type_vars,
    )?;

    let (optional, default_value, final_field_type, reject_null) = resolve_field_optionality(
        schema_codegen::FieldWireFacts::of(field).with_required(field.required && parent_required),
        schema,
        direction,
        field_type,
    );

    let (sanitized, alias) = sanitize_field_name_with_alias(field.name(), field.serde_name());
    Ok(templates::Field {
        name: sanitized,
        type_annotation: final_field_type,
        description: Some(format!(
            "(flattened{}) {}",
            if depth > 1 {
                format!(" depth={depth}")
            } else {
                String::new()
            },
            field.description()
        )),
        deprecation_note: field.deprecation().map(|d| d.message()),
        optional,
        default_value,
        alias,

        is_partial: is_partial_field(field),

        reject_null,
    })
}

/// Handle flattened enum fields by emitting the enum as a typed field.
///
/// For internally-tagged enums (`#[serde(tag = "...")]`), serde merges the
/// tag + variant fields into the parent struct. Pydantic can't directly
/// represent this, so we emit the enum's Python union type as a regular field.
/// The model uses `extra="allow"` to accept the flattened wire format.
#[allow(clippy::too_many_arguments)]
fn collect_flattened_enum_fields(
    enum_def: &reflectapi_schema::Enum,
    type_ref: &TypeReference,
    schema: &Schema,
    direction: schema_codegen::Direction,
    implemented_types: &BTreeMap<String, String>,
    class_names: &BTreeMap<String, String>,
    active_generics: &[String],
    parent_required: bool,
    used_type_vars: &mut BTreeSet<String>,
    collected_fields: &mut Vec<templates::Field>,
    original_field_name: Option<&str>,
) -> anyhow::Result<()> {
    let enum_python_type = type_ref_to_python_type(
        type_ref,
        schema,
        implemented_types,
        class_names,
        active_generics,
        used_type_vars,
    )?;

    // Use the original Rust field name if available, otherwise derive from type name
    let field_name = original_field_name
        .map(|s| s.to_string())
        .unwrap_or_else(|| {
            type_ref
                .name
                .split("::")
                .last()
                .unwrap_or(&type_ref.name)
                .to_lowercase()
        });
    let (sanitized, alias) = sanitize_field_name_with_alias(&field_name, &field_name);

    // A synthesized flattened enum field inherits the parent's presence.
    let (optional, default_value, final_type, reject_null) = resolve_field_optionality(
        schema_codegen::FieldWireFacts {
            type_ref,
            required: parent_required,
            named: true,
            flattened: false,
            serialize_with: false,
            deserialize_with: false,
        },
        schema,
        direction,
        enum_python_type,
    );

    collected_fields.push(templates::Field {
        name: sanitized,
        type_annotation: final_type,
        description: Some(format!("(flattened enum: {})", enum_def.name)),
        deprecation_note: None,
        optional,
        default_value,
        alias,

        is_partial: false,

        reject_null,
    });

    Ok(())
}

/// Python classes a `NewType` can be made of. `NewType` needs a class, and
/// `bool` can't be subclassed.
const NEW_TYPE_BASES: &[&str] = &[
    "str",
    "int",
    "float",
    "bytes",
    "UUID",
    "date",
    "Path",
    "IPv4Address",
    "IPv6Address",
];

/// The Python class a `#[reflectapi(distinct)]` newtype is a `NewType` of:
/// the type it wraps, if that's one of [`NEW_TYPE_BASES`] and the newtype
/// isn't generic. Any other distinct type, such as one around an `Option`, a
/// container, a timestamp or a model, is written as the type it wraps, as an
/// ordinary newtype is.
fn distinct_new_type_base(
    struct_def: &reflectapi_schema::Struct,
    schema: &Schema,
    implemented_types: &BTreeMap<String, String>,
    class_names: &BTreeMap<String, String>,
) -> anyhow::Result<Option<String>> {
    if !struct_def.distinct || !struct_def.parameters.is_empty() {
        return Ok(None);
    }
    let Some(inner) = schema_codegen::wrapped_field(struct_def) else {
        return Ok(None);
    };
    let base = type_ref_to_python_type_simple(
        &inner.type_ref,
        schema,
        implemented_types,
        class_names,
        &[],
    )?;
    Ok(NEW_TYPE_BASES.contains(&base.as_str()).then_some(base))
}

fn render_struct(
    struct_def: &reflectapi_schema::Struct,
    schema: &Schema,
    implemented_types: &BTreeMap<String, String>,
    class_names: &BTreeMap<String, String>,
    used_type_vars: &mut BTreeSet<String>,
) -> anyhow::Result<String> {
    let direction = schema_codegen::Direction::of(schema, &struct_def.name);
    // Check if this struct has any flattened fields
    let has_flattened = struct_def.fields.iter().any(|field| field.flattened());

    if has_flattened {
        // Use runtime flatten support
        return render_struct_with_flatten(
            struct_def,
            schema,
            implemented_types,
            class_names,
            used_type_vars,
        );
    }

    if let Some(base) = distinct_new_type_base(struct_def, schema, implemented_types, class_names)?
    {
        let name = python_class_name(&struct_def.name, class_names);
        let mut code = String::new();
        for line in struct_def.description.lines() {
            code.push_str(format!("# {line}").trim_end());
            code.push('\n');
        }
        code.push_str(&format!("{name} = NewType(\"{name}\", {base})\n"));
        return Ok(code);
    }

    // A newtype or one-field transparent struct is written as its field, so
    // references use the field's type and the struct gets no class.
    if schema_codegen::wrapped_field(struct_def).is_some() {
        return Ok(String::new());
    }

    if struct_def.is_tuple() {
        let active_generics: Vec<String> =
            struct_def.parameters().map(|p| p.name.clone()).collect();
        for generic in &active_generics {
            used_type_vars.insert(generic.clone());
        }

        let element_types = struct_def
            .fields
            .iter()
            .map(|field| {
                let base_field_type = type_ref_to_python_type(
                    &field.type_ref,
                    schema,
                    implemented_types,
                    class_names,
                    &active_generics,
                    used_type_vars,
                )?;
                let (_, _, field_type, _) = resolve_field_optionality(
                    schema_codegen::FieldWireFacts::of(field),
                    schema,
                    direction,
                    base_field_type,
                );
                Ok(field_type)
            })
            .collect::<Result<Vec<_>, anyhow::Error>>()?;
        let tuple_type = format!("tuple[{}]", element_types.join(", "));
        let class_name = python_class_name(&struct_def.name, class_names);
        return Ok(format!(
            "class {class_name}(RootModel[{tuple_type}]):\n    root: {tuple_type}\n\n"
        ));
    }

    // Collect active generic parameter names for this struct, mapping to descriptive names
    let active_generics: Vec<String> = struct_def.parameters().map(|p| p.name.clone()).collect();

    // Track used generic type variables
    for generic in &active_generics {
        used_type_vars.insert(generic.clone());
    }

    // Separate regular fields from flattened fields
    let regular_fields = struct_def
        .fields
        .iter()
        .filter(|field| !field.flattened())
        .map(|field| {
            let base_field_type = type_ref_to_python_type(
                &field.type_ref,
                schema,
                implemented_types,
                class_names,
                &active_generics,
                used_type_vars,
            )?;

            let (optional, default_value, field_type, reject_null) = resolve_field_optionality(
                schema_codegen::FieldWireFacts::of(field),
                schema,
                direction,
                base_field_type,
            );

            let (sanitized, alias) =
                sanitize_field_name_with_alias(field.name(), field.serde_name());
            Ok(templates::Field {
                name: sanitized,
                type_annotation: field_type,
                description: Some(field.description().to_string()),
                deprecation_note: field.deprecation().map(|d| d.message()),
                optional,
                default_value,
                alias,

                is_partial: is_partial_field(field),

                reject_null,
            })
        })
        .collect::<Result<Vec<_>, anyhow::Error>>()?;

    // Note: flattened fields are handled by render_struct_with_flatten (early return
    // at the top of this function). This path only handles non-flattened structs.
    let all_fields = regular_fields;

    // Check if this is a generic struct (has type parameters)
    let has_generics = !struct_def.parameters.is_empty();
    let class_name = python_class_name(&struct_def.name, class_names);

    let class_template = templates::DataClass {
        name: class_name,
        description: Some(struct_def.description().to_string()),
        fields: all_fields,
        is_tuple: false,
        is_generic: has_generics,
        generic_params: active_generics.clone(),
        flattened_groups: Vec::new(),
    };

    Ok(class_template.render())
}

fn render_enum(
    enum_def: &reflectapi_schema::Enum,
    schema: &Schema,
    implemented_types: &BTreeMap<String, String>,
    class_names: &BTreeMap<String, String>,
    used_type_vars: &mut BTreeSet<String>,
) -> anyhow::Result<String> {
    use reflectapi_schema::Representation;

    // Check if this is a tagged enum (internally tagged)
    match &enum_def.representation {
        Representation::Internal { tag } => {
            let (rendered, _union_variant_names) = render_internally_tagged_enum(
                enum_def,
                tag,
                schema,
                implemented_types,
                class_names,
                used_type_vars,
            )?;

            Ok(rendered)
        }
        Representation::Adjacent { tag, content } => {
            // Adjacently tagged enums are represented as { tag: "Variant", content: ... }
            let (rendered, _union_variant_names) = render_adjacently_tagged_enum(
                enum_def,
                tag,
                content,
                schema,
                implemented_types,
                class_names,
                used_type_vars,
            )?;

            Ok(rendered)
        }
        Representation::None => {
            // Untagged enums
            render_untagged_enum(
                enum_def,
                schema,
                implemented_types,
                class_names,
                used_type_vars,
            )
        }
        _ => {
            // Check if this is a primitive-represented enum (has discriminant values)
            let has_discriminants = enum_def.variants.iter().any(|v| v.discriminant.is_some());

            if has_discriminants {
                render_primitive_enum(enum_def, class_names)
            } else {
                // Check if this has complex variants (tuple or struct variants)
                // An empty tuple variant `A()` counts as a unit here.
                let has_complex_variants = enum_def.variants.iter().any(|v| {
                    !matches!(
                        schema_codegen::Shape::of(&v.fields),
                        schema_codegen::Shape::Unit | schema_codegen::Shape::Tuple([])
                    )
                });

                if has_complex_variants {
                    // This is an externally tagged enum with complex variants
                    render_externally_tagged_enum(
                        enum_def,
                        schema,
                        implemented_types,
                        class_names,
                        used_type_vars,
                    )
                } else {
                    // Simple string enum
                    let variants = enum_def
                        .variants
                        .iter()
                        .map(|variant| templates::EnumVariant {
                            name: to_screaming_snake_case(variant.name()),
                            value: variant.serde_name().to_string(),
                            description: Some(variant.description().to_string()),
                        })
                        .collect();

                    let enum_template = templates::EnumClass {
                        name: python_class_name(&enum_def.name, class_names),
                        description: Some(enum_def.description().to_string()),
                        variants,
                        fallback: enum_def
                            .variants
                            .iter()
                            .find(|variant| variant.other)
                            .map(|variant| to_screaming_snake_case(variant.name())),
                    };
                    if enum_def.open {
                        let enum_name = python_class_name(&enum_def.name, class_names);
                        let known_name = allocate_enum_companion_name(
                            &format!("{enum_name}Known"),
                            enum_def,
                            class_names,
                        );
                        let unknown_name = allocate_enum_companion_name(
                            &format!("{enum_name}Unknown"),
                            enum_def,
                            class_names,
                        );
                        let known_code = templates::EnumClass {
                            name: known_name.clone(),
                            description: Some(enum_def.description().to_string()),
                            variants: enum_template.variants,
                            fallback: None,
                        }
                        .render();
                        let tags = enum_tag_set(enum_def);
                        let known_variants_json_schema = KNOWN_VARIANTS_JSON_SCHEMA;
                        let mut result = format!(
                            "{known_code}\nclass {unknown_name}(UnknownEnumValue):\n    pass\n\nclass {enum_name}(RootModel[Union[{known_name}, {unknown_name}]]):\n    root: Union[{known_name}, {unknown_name}]\n\n    @model_validator(mode='before')\n    @classmethod\n    def _classify(cls, data):\n        return _classify_tagged_enum(data, {tags}, representation='external', unknown_type={unknown_name}, unit_tags={tags})\n\n{known_variants_json_schema}"
                        );
                        for variant in &enum_def.variants {
                            let member = to_screaming_snake_case(variant.name());
                            result.push_str(&format!(
                                "setattr({enum_name}, {}, {known_name}.{member})\n",
                                python_string_literal(&member),
                            ));
                        }
                        Ok(result)
                    } else {
                        Ok(enum_template.render())
                    }
                }
            }
        }
    }
}

/// An open enum's JSON schema lists its known variants only.
const KNOWN_VARIANTS_JSON_SCHEMA: &str = "    @classmethod\n    def __get_pydantic_json_schema__(cls, core_schema, handler):\n        return _known_variants_json_schema(core_schema, handler)\n\n";

fn allocate_enum_companion_name(
    preferred: &str,
    enum_def: &reflectapi_schema::Enum,
    class_names: &BTreeMap<String, String>,
) -> String {
    let enum_name = python_class_name(&enum_def.name, class_names);
    let occupied = |candidate: &str| {
        class_names.values().any(|name| name == candidate)
            || enum_def.variants.iter().any(|v| {
                let suffix = to_pascal_case(v.name());
                candidate == format!("{enum_name}{suffix}")
                    || candidate == format!("{enum_name}{suffix}Variant")
                    || candidate == format!("{enum_name}{suffix}Content")
            })
    };
    if !occupied(preferred) {
        return preferred.to_string();
    }
    for index in 2.. {
        let candidate = format!("{preferred}{index}");
        if !occupied(&candidate) {
            return candidate;
        }
    }
    unreachable!()
}

fn enum_tag_set(enum_def: &reflectapi_schema::Enum) -> String {
    if enum_def.variants.is_empty() {
        return "frozenset()".to_string();
    }
    format!("frozenset({})", enum_tag_tuple(enum_def))
}

/// The enum's wire tags as a Python tuple literal.
fn enum_tag_tuple(enum_def: &reflectapi_schema::Enum) -> String {
    if enum_def.variants.is_empty() {
        return "()".to_string();
    }
    let tags = enum_def
        .variants
        .iter()
        .map(|v| python_string_literal(v.serde_name()))
        .collect::<Vec<_>>()
        .join(", ");
    format!("({tags},)")
}

fn enum_unit_tag_set(enum_def: &reflectapi_schema::Enum) -> String {
    let tags = enum_def
        .variants
        .iter()
        .filter(|v| {
            matches!(
                schema_codegen::Shape::of(&v.fields),
                schema_codegen::Shape::Unit
            )
        })
        .map(|v| python_string_literal(v.serde_name()))
        .collect::<Vec<_>>();
    if tags.is_empty() {
        "frozenset()".to_string()
    } else {
        format!("frozenset(({},))", tags.join(", "))
    }
}

fn render_forward_compatible_tagged_union(
    enum_def: &reflectapi_schema::Enum,
    enum_name: &str,
    variants: &[templates::UnionVariant],
    tag_field: &str,
    generic_params: &[String],
    class_names: &BTreeMap<String, String>,
) -> String {
    let mut code = String::new();
    let unknown_name = if enum_def.open {
        let name =
            allocate_enum_companion_name(&format!("{enum_name}Unknown"), enum_def, class_names);
        code.push_str(&format!("class {name}(UnknownEnumValue):\n    pass\n\n"));
        Some(name)
    } else {
        None
    };
    let variant_types = variants
        .iter()
        .map(|v| v.type_annotation.as_str())
        .collect::<Vec<_>>();
    let known_type = if variant_types.len() > 1 {
        format!(
            "Annotated[Union[{}], Field(discriminator={})]",
            variant_types.join(", "),
            python_string_literal(tag_field)
        )
    } else {
        variant_types.first().copied().unwrap_or("None").to_string()
    };
    let root_type = match &unknown_name {
        Some(name) => format!("Union[{known_type}, {name}]"),
        None => known_type,
    };
    let generic_inherits = if generic_params.is_empty() {
        String::new()
    } else {
        format!(", Generic[{}]", generic_params.join(", "))
    };
    code.push_str(&format!(
        "class {enum_name}(RootModel[{root_type}]{generic_inherits}):\n    root: {root_type}\n\n"
    ));
    let fallback = enum_def
        .variants
        .iter()
        .find(|v| v.other)
        .map(|v| format!(", fallback_tag={}", python_string_literal(v.serde_name())))
        .unwrap_or_default();
    let unknown = unknown_name
        .map(|name| format!(", unknown_type={name}"))
        .unwrap_or_default();
    let (representation, adjacent_args) = match &enum_def.representation {
        reflectapi_schema::Representation::Adjacent { content, .. } => (
            "adjacent",
            format!(
                ", content_field={}, unit_tags={}",
                python_string_literal(content),
                enum_unit_tag_set(enum_def),
            ),
        ),
        _ => ("tagged", String::new()),
    };
    code.push_str(&format!(
        "    @model_validator(mode='before')\n    @classmethod\n    def _classify(cls, data):\n        return _classify_tagged_enum(data, {}, representation='{representation}', tag_field={}{}{}{})\n\n",
        enum_tag_set(enum_def), python_string_literal(tag_field), adjacent_args, fallback, unknown,
    ));
    if enum_def.open {
        code.push_str(KNOWN_VARIANTS_JSON_SCHEMA);
    }
    code
}

fn render_adjacently_tagged_enum(
    enum_def: &reflectapi_schema::Enum,
    tag: &str,
    content: &str,
    schema: &Schema,
    implemented_types: &BTreeMap<String, String>,
    class_names: &BTreeMap<String, String>,
    used_type_vars: &mut BTreeSet<String>,
) -> anyhow::Result<(String, Vec<String>)> {
    let direction = schema_codegen::Direction::of(schema, &enum_def.name);
    let enum_name = python_class_name(&enum_def.name, class_names);

    let mut variant_class_definitions: Vec<String> = Vec::new();
    let mut union_variant_names: Vec<String> = Vec::new();
    let generic_params: Vec<String> = infer_enum_generic_params(enum_def, schema);

    // Track used generic type variables
    for generic in &generic_params {
        used_type_vars.insert(generic.clone());
    }

    let is_generic = !generic_params.is_empty();

    // Generate individual variant classes, each with the tag field as Literal discriminator
    for variant in &enum_def.variants {
        let variant_class_name = format!("{}{}", enum_name, to_pascal_case(variant.name()));

        // For generic enums, add type parameters to union variant names
        if is_generic {
            let params_str = generic_params.join(", ");
            union_variant_names.push(format!("{variant_class_name}[{params_str}]"));
        } else {
            union_variant_names.push(variant_class_name.clone());
        }

        // Start with the tag discriminator field
        let discriminator_default_value = Some(format!("\"{}\"", variant.serde_name()));
        let mut fields = vec![templates::Field {
            name: tag.to_string(),
            type_annotation: format!("Literal['{}']", variant.serde_name()),
            description: Some("Discriminator field".to_string()),
            deprecation_note: None,
            optional: false,
            default_value: discriminator_default_value,
            alias: None,

            is_partial: false,

            reject_null: false,
        }];

        // Add the content field based on variant type
        match schema_codegen::Shape::of(&variant.fields) {
            schema_codegen::Shape::Unit => {
                // Unit variant: only the tag field, no content field needed.
                // The content field is optional and absent on the wire.
            }
            schema_codegen::Shape::Newtype(field) => {
                // Tuple variant: add content field with the appropriate type
                let field_type = type_ref_to_python_type(
                    &field.type_ref,
                    schema,
                    implemented_types,
                    class_names,
                    &generic_params,
                    used_type_vars,
                )?;
                fields.push(templates::Field {
                    name: content.to_string(),
                    type_annotation: field_type,
                    description: Some(field.description().to_string()),
                    deprecation_note: field.deprecation().map(|d| d.message()),
                    optional: false,
                    default_value: None,
                    alias: None,

                    is_partial: false,

                    reject_null: false,
                });
            }
            schema_codegen::Shape::Tuple(unnamed_fields) => {
                // Multi-field tuple: content is a list
                // Resolve types for side-effects (populates used_type_vars)
                for f in unnamed_fields {
                    type_ref_to_python_type(
                        &f.type_ref,
                        schema,
                        implemented_types,
                        class_names,
                        &generic_params,
                        used_type_vars,
                    )?;
                }
                fields.push(templates::Field {
                    name: content.to_string(),
                    type_annotation: "list[Any]".to_string(),
                    description: Some("Tuple variant fields".to_string()),
                    deprecation_note: None,
                    optional: false,
                    default_value: None,
                    alias: None,

                    is_partial: false,

                    reject_null: false,
                });
            }
            schema_codegen::Shape::Struct(named_fields) => {
                // Struct variant: we need a nested content model, then reference it
                // First generate the content model
                let content_class_name = format!("{variant_class_name}Content");
                let mut content_fields = Vec::new();
                for field in named_fields {
                    let field_type = type_ref_to_python_type(
                        &field.type_ref,
                        schema,
                        implemented_types,
                        class_names,
                        &generic_params,
                        used_type_vars,
                    )?;
                    let (optional, default_value, final_field_type, reject_null) =
                        resolve_field_optionality(
                            schema_codegen::FieldWireFacts::of(field),
                            schema,
                            direction,
                            field_type,
                        );
                    let (sanitized, alias) =
                        sanitize_field_name_with_alias(field.name(), field.serde_name());
                    content_fields.push(templates::Field {
                        name: sanitized,
                        type_annotation: final_field_type,
                        description: Some(field.description().to_string()),
                        deprecation_note: field.deprecation().map(|d| d.message()),
                        optional,
                        default_value,
                        alias,

                        is_partial: is_partial_field(field),

                        reject_null,
                    });
                }
                let content_model = templates::DataClass {
                    name: content_class_name.clone(),
                    description: Some(format!("{} content", variant.name())),
                    fields: content_fields,
                    is_tuple: false,
                    is_generic,
                    generic_params: generic_params.clone(),
                    flattened_groups: Vec::new(),
                };
                variant_class_definitions.push(content_model.render());

                // Reference the content model in the variant class
                let content_type = if is_generic {
                    format!("{}[{}]", content_class_name, generic_params.join(", "))
                } else {
                    content_class_name
                };
                fields.push(templates::Field {
                    name: content.to_string(),
                    type_annotation: content_type,
                    description: Some(format!("{} content", variant.name())),
                    deprecation_note: None,
                    optional: false,
                    default_value: None,
                    alias: None,

                    is_partial: false,

                    reject_null: false,
                });
            }
        }

        // Generate the variant class
        let variant_template = templates::DataClass {
            name: variant_class_name,
            description: Some(variant.description().to_string()),
            fields,
            is_tuple: false,
            is_generic,
            generic_params: generic_params.clone(),
            flattened_groups: Vec::new(),
        };

        variant_class_definitions.push(variant_template.render());
    }

    // Generate the discriminated union using the same pattern as internally tagged enums
    let union_variants_for_template: Vec<templates::UnionVariant> = enum_def
        .variants
        .iter()
        .enumerate()
        .map(|(i, variant)| {
            let variant_class_name = format!("{}{}", enum_name, to_pascal_case(variant.name()));
            let full_type_annotation = &union_variant_names[i];

            templates::UnionVariant {
                name: variant.name().to_string(),
                type_annotation: full_type_annotation.clone(),
                base_name: variant_class_name,
                description: Some(variant.description().to_string()),
            }
        })
        .collect();

    let union_template = templates::UnionClass {
        name: enum_name.clone(),
        description: Some(enum_def.description().to_string()),
        variants: union_variants_for_template,
        discriminator_field: tag.to_string(),
        is_generic,
        generic_params: generic_params.clone(),
    };

    let union_definition = if enum_def.open || enum_def.variants.iter().any(|v| v.other) {
        render_forward_compatible_tagged_union(
            enum_def,
            &enum_name,
            &union_template.variants,
            tag,
            &generic_params,
            class_names,
        )
    } else {
        union_template.render()
    };

    // Combine all parts
    let mut result = String::new();

    // Add variant class definitions (content models + variant models)
    result.push_str(&variant_class_definitions.join("\n\n"));
    if !result.is_empty() {
        result.push_str("\n\n");
    }

    // Add union definition
    result.push_str(&union_definition);
    result.push_str("\n\n");

    Ok((result, union_variant_names))
}

fn render_externally_tagged_enum(
    enum_def: &reflectapi_schema::Enum,
    schema: &Schema,
    implemented_types: &BTreeMap<String, String>,
    class_names: &BTreeMap<String, String>,
    used_type_vars: &mut BTreeSet<String>,
) -> anyhow::Result<String> {
    let direction = schema_codegen::Direction::of(schema, &enum_def.name);
    use schema_codegen::Shape;

    let enum_name = python_class_name(&enum_def.name, class_names);
    let mut variant_models = Vec::new();
    let mut union_variants = Vec::new();

    // Collect per-variant data for the compact helper-based approach
    let mut variant_entries = Vec::new(); // (wire_name, handler_expr)
    let mut serializer_entries = Vec::new(); // (wire_name, check_expr, serialize_expr)
    let mut variant_class_names = Vec::new(); // class names for isinstance checks
    let mut schema_entries = Vec::new(); // (wire_name, shape) for the JSON schema

    // Collect active generic parameter names for this enum
    let generic_params: Vec<String> = infer_enum_generic_params(enum_def, schema);

    // Track used generic type variables
    for generic in &generic_params {
        used_type_vars.insert(generic.clone());
    }

    // Generate variant models and build validation/serialization logic
    for variant in &enum_def.variants {
        let variant_name = variant.name();
        let wire_name = variant.serde_name();

        let shape = schema_codegen::Shape::of(&variant.fields);
        schema_entries.push(format!(
            "({}, \"{}\")",
            python_string_literal(wire_name),
            json_schema_shape(shape)
        ));
        match shape {
            Shape::Unit => {
                // Unit variant: represented as string literal
                union_variants.push(format!("Literal[{variant_name:?}]"));

                variant_entries.push(format!("\"{wire_name}\": \"_unit\""));
                serializer_entries.push(format!(
                    "\"{wire_name}\": (lambda r: r == \"{wire_name}\", lambda r: \"{wire_name}\")"
                ));
            }
            Shape::Newtype(_) | Shape::Tuple(_) => {
                // Tuple variant: create a model class
                let variant_class_name =
                    format!("{}{}Variant", enum_name, to_pascal_case(variant_name));
                variant_class_names.push(variant_class_name.clone());
                let mut fields = Vec::new();
                let mut field_names = Vec::new();

                for (i, field) in shape.fields().iter().enumerate() {
                    let field_type = type_ref_to_python_type(
                        &field.type_ref,
                        schema,
                        implemented_types,
                        class_names,
                        &generic_params,
                        used_type_vars,
                    )?;

                    let field_name = format!("field_{i}");
                    field_names.push(field_name.clone());

                    fields.push(templates::Field {
                        name: field_name,
                        type_annotation: field_type,
                        description: Some(field.description().to_string()),
                        deprecation_note: field.deprecation().map(|d| d.message()),
                        optional: false,
                        default_value: None,
                        alias: None,

                        is_partial: is_partial_field(field),

                        reject_null: false,
                    });
                }

                let variant_model = templates::DataClass {
                    name: variant_class_name.clone(),
                    description: Some(format!("{variant_name} variant")),
                    fields,
                    is_tuple: true,
                    is_generic: !generic_params.is_empty(),
                    generic_params: generic_params.clone(),
                    flattened_groups: Vec::new(),
                };

                variant_models.push(variant_model.render());
                let union_member = if !generic_params.is_empty() {
                    format!("{}[{}]", variant_class_name, generic_params.join(", "))
                } else {
                    variant_class_name.clone()
                };
                union_variants.push(union_member);

                // For tuple variants, the JSON value can be a single value or array
                if matches!(shape, Shape::Newtype(_)) {
                    variant_entries.push(format!(
                        "\"{wire_name}\": lambda v: {variant_class_name}(field_0=v)"
                    ));
                    serializer_entries.push(format!(
                        "\"{wire_name}\": (lambda r: isinstance(r, {variant_class_name}), lambda r: {{\"{wire_name}\": r.field_0}})"
                    ));
                } else {
                    let assigns = field_names
                        .iter()
                        .enumerate()
                        .map(|(i, name)| format!("{name}=v[{i}]"))
                        .collect::<Vec<_>>()
                        .join(", ");
                    let length_check = if enum_def.open {
                        format!("isinstance(v, list) and len(v) == {}", field_names.len())
                    } else {
                        "isinstance(v, list)".to_string()
                    };
                    let expected = if enum_def.open {
                        "tuple payload for variant"
                    } else {
                        "list for tuple variant"
                    };
                    variant_entries.push(format!(
                        "\"{wire_name}\": lambda v: {variant_class_name}({assigns}) if {length_check} else (_ for _ in ()).throw(ValueError(\"Expected {expected} {wire_name}\"))"
                    ));
                    let field_accesses = field_names
                        .iter()
                        .map(|name| format!("r.{name}"))
                        .collect::<Vec<_>>()
                        .join(", ");
                    serializer_entries.push(format!(
                        "\"{wire_name}\": (lambda r: isinstance(r, {variant_class_name}), lambda r: {{\"{wire_name}\": [{field_accesses}]}})"
                    ));
                }
            }
            Shape::Struct(named_fields) => {
                // Struct variant: create a model class
                let variant_class_name =
                    format!("{}{}Variant", enum_name, to_pascal_case(variant_name));
                variant_class_names.push(variant_class_name.clone());
                let mut fields = Vec::new();

                for field in named_fields {
                    let field_type = type_ref_to_python_type(
                        &field.type_ref,
                        schema,
                        implemented_types,
                        class_names,
                        &generic_params,
                        used_type_vars,
                    )?;

                    let (optional, default_value, final_field_type, reject_null) =
                        resolve_field_optionality(
                            schema_codegen::FieldWireFacts::of(field),
                            schema,
                            direction,
                            field_type,
                        );

                    let (sanitized, alias) =
                        sanitize_field_name_with_alias(field.name(), field.serde_name());
                    fields.push(templates::Field {
                        name: sanitized,
                        type_annotation: final_field_type,
                        description: Some(field.description().to_string()),
                        deprecation_note: field.deprecation().map(|d| d.message()),
                        optional,
                        default_value,
                        alias,

                        is_partial: is_partial_field(field),

                        reject_null,
                    });
                }

                let variant_model = templates::DataClass {
                    name: variant_class_name.clone(),
                    description: Some(format!("{variant_name} variant")),
                    fields,
                    is_tuple: false,
                    is_generic: !generic_params.is_empty(),
                    generic_params: generic_params.clone(),
                    flattened_groups: Vec::new(),
                };

                variant_models.push(variant_model.render());
                let union_member = if !generic_params.is_empty() {
                    format!("{}[{}]", variant_class_name, generic_params.join(", "))
                } else {
                    variant_class_name.clone()
                };
                union_variants.push(union_member);

                let parse_value = if enum_def.open {
                    format!("{variant_class_name}.model_validate(v)")
                } else {
                    format!("{variant_class_name}(**v)")
                };
                variant_entries.push(format!("\"{wire_name}\": lambda v: {parse_value}"));
                serializer_entries.push(format!(
                    "\"{wire_name}\": (lambda r: isinstance(r, {variant_class_name}), lambda r: {{\"{wire_name}\": r.model_dump(by_alias=True)}})"
                ));
            }
        }
    }

    // Check if this enum is generic
    let is_generic = !generic_params.is_empty();
    let unknown_class_name = if enum_def.open {
        let name =
            allocate_enum_companion_name(&format!("{enum_name}Unknown"), enum_def, class_names);
        union_variants.push(name.clone());
        Some(name)
    } else {
        None
    };

    // Render using compact helper-based template
    let template = templates::ExternallyTaggedEnumCompact {
        name: enum_name.clone(),
        description: if enum_def.description().is_empty() {
            None
        } else {
            Some(sanitize_description(enum_def.description()))
        },
        variant_models,
        union_variants: union_variants.join(", "),
        is_single_variant: union_variants.len() == 1,
        variant_entries,
        serializer_entries,
        schema_entries,
        variant_class_names,
        is_generic,
        generic_params: generic_params.clone(),
        unknown_class_name,
    };
    let enum_code = template.render();

    Ok(enum_code)
}

/// How the runtime's JSON schema helpers name a variant's shape.
fn json_schema_shape(shape: schema_codegen::Shape<'_>) -> &'static str {
    match shape {
        schema_codegen::Shape::Unit => "unit",
        schema_codegen::Shape::Newtype(_) => "newtype",
        schema_codegen::Shape::Tuple(_) => "tuple",
        schema_codegen::Shape::Struct(_) => "struct",
    }
}

fn render_primitive_enum(
    enum_def: &reflectapi_schema::Enum,
    class_names: &BTreeMap<String, String>,
) -> anyhow::Result<String> {
    // Determine if this is an integer or float enum
    let is_float_enum = false;
    let mut enum_variants = Vec::new();

    for variant in &enum_def.variants {
        if let Some(discriminant) = variant.discriminant {
            // Check if any discriminant suggests this should be a float enum
            // For now, we'll treat all as integers unless we find a way to detect floats
            enum_variants.push(templates::PrimitiveEnumVariant {
                name: to_screaming_snake_case(variant.name()),
                value: discriminant.to_string(),
                description: Some(variant.description().to_string()),
            });
        } else {
            // If a variant doesn't have a discriminant, this shouldn't be a primitive enum
            return Err(anyhow::anyhow!(
                "Primitive enum {} has variant {} without discriminant",
                enum_def.name,
                variant.name()
            ));
        }
    }

    let enum_template = templates::PrimitiveEnumClass {
        name: python_class_name(&enum_def.name, class_names),
        description: Some(enum_def.description().to_string()),
        variants: enum_variants,
        is_int_enum: !is_float_enum,
    };

    Ok(enum_template.render())
}

fn render_internally_tagged_enum(
    enum_def: &reflectapi_schema::Enum,
    tag: &str,
    schema: &Schema,
    implemented_types: &BTreeMap<String, String>,
    class_names: &BTreeMap<String, String>,
    used_type_vars: &mut BTreeSet<String>,
) -> anyhow::Result<(String, Vec<String>)> {
    let direction = schema_codegen::Direction::of(schema, &enum_def.name);
    use reflectapi_schema::Type;

    let enum_name = python_class_name(&enum_def.name, class_names);
    let mut variant_class_definitions: Vec<String> = Vec::new();
    let mut union_variant_names: Vec<String> = Vec::new();

    // Check if this enum is generic
    let generic_params: Vec<String> = infer_enum_generic_params(enum_def, schema);

    // Track used generic type variables
    for generic in &generic_params {
        used_type_vars.insert(generic.clone());
    }

    let is_generic = !generic_params.is_empty();

    // TypeVar definitions are emitted once at the top of the file;
    // inline declarations are suppressed to avoid collisions with class names.

    // Generate individual classes for each variant
    for variant in &enum_def.variants {
        let variant_class_name = format!("{}{}", enum_name, to_pascal_case(variant.name()));

        // For generic enums, add the type parameters to the union variant names
        if is_generic {
            let params_str = generic_params.join(", ");
            union_variant_names.push(format!("{variant_class_name}[{params_str}]"));
        } else {
            union_variant_names.push(variant_class_name.clone());
        }

        // Start with discriminator field
        // Always set a default value for the discriminator to simplify construction
        let discriminator_default_value = Some(format!("\"{}\"", variant.serde_name()));

        let mut fields = vec![templates::Field {
            name: tag.to_string(),
            type_annotation: format!("Literal['{}']", variant.serde_name()),
            description: Some("Discriminator field".to_string()),
            deprecation_note: None,
            optional: false,
            default_value: discriminator_default_value,
            alias: None,

            is_partial: false,

            reject_null: false,
        }];

        // Handle variant fields based on type
        match schema_codegen::Shape::of(&variant.fields) {
            schema_codegen::Shape::Tuple(unnamed_fields) => anyhow::bail!(
                "Internally tagged tuple variants must contain exactly one type, found {} in variant {}",
                unnamed_fields.len(),
                variant.name()
            ),
            schema_codegen::Shape::Newtype(inner_field) => {
                // Tuple variant - flatten the inner type's fields
                let mut inner_type_name = &inner_field.type_ref.name;

                // Handle Box<T> by looking inside the Box to find the actual struct
                if inner_type_name == "std::boxed::Box" {
                    if let Some(boxed_arg) = inner_field.type_ref.type_argument(0) {
                        inner_type_name = &boxed_arg.name;
                    } else {
                        return Err(anyhow::anyhow!(
                            "Tuple variant {} contains Box without type argument",
                            variant.name()
                        ));
                    }
                }

                // Get the inner type definition from schema
                let inner_type_def = schema
                    .get_type(inner_type_name)
                    .ok_or_else(|| anyhow::anyhow!("Type {inner_type_name} not found in schema"))?;

                // The inner type must be a struct for flattening to work
                match inner_type_def {
                    Type::Struct(inner_struct) => {
                        // Flatten the struct's fields into this variant class
                        let struct_fields = match schema_codegen::Shape::of(&inner_struct.fields) {
                            schema_codegen::Shape::Struct(fields) => fields,
                            _ => {
                                return Err(anyhow::anyhow!(
                                    "Tuple variant {} contains a struct with non-named fields, which cannot be flattened",
                                    variant.name()
                                ));
                            }
                        };

                        for struct_field in struct_fields {
                            if struct_field.flattened() {
                                // Recurse into the flattened type and lift
                                // its fields into this variant; otherwise
                                // the wire shape gets a wrapper layer that
                                // serde never produced.
                                let nested = collect_flattened_fields(
                                    struct_field,
                                    schema,
                                    direction,
                                    implemented_types,
                                    class_names,
                                    &generic_params,
                                    used_type_vars,
                                )?;
                                fields.extend(nested);
                                continue;
                            }
                            let field_type = type_ref_to_python_type(
                                &struct_field.type_ref,
                                schema,
                                implemented_types,
                                class_names,
                                &generic_params,
                                used_type_vars,
                            )?;

                            let (optional, default_value, final_field_type, reject_null) =
                                resolve_field_optionality(
                                    schema_codegen::FieldWireFacts::of(struct_field),
                                    schema,
                                    direction,
                                    field_type,
                                );

                            let (sanitized, alias) = sanitize_field_name_with_alias(
                                struct_field.name(),
                                struct_field.serde_name(),
                            );
                            fields.push(templates::Field {
                                name: sanitized,
                                type_annotation: final_field_type,
                                description: Some(struct_field.description().to_string()),
                                deprecation_note: struct_field.deprecation().map(|d| d.message()),
                                optional,
                                default_value,
                                alias,

                                is_partial: is_partial_field(struct_field),

                                reject_null,
                            });
                        }
                    }
                    Type::Enum(_) | Type::Primitive(_) => {
                        // For non-struct tuple variants, handle them like regular internally tagged enum variants
                        // Add a single field with the inner type
                        let field_type = type_ref_to_python_type(
                            &inner_field.type_ref,
                            schema,
                            implemented_types,
                            class_names,
                            &generic_params,
                            used_type_vars,
                        )?;

                        fields.push(templates::Field {
                            name: "value".to_string(), // Use generic field name since it's not a struct
                            type_annotation: field_type,
                            description: Some("Tuple variant value".to_string()),
                            deprecation_note: None,
                            optional: false,
                            default_value: None,
                            alias: None,

                            is_partial: is_partial_field(inner_field),

                            reject_null: false,
                        });
                    }
                }
            }
            schema_codegen::Shape::Struct(named_fields) => {
                // Struct variant - handle normally
                for field in named_fields {
                    let field_type = type_ref_to_python_type(
                        &field.type_ref,
                        schema,
                        implemented_types,
                        class_names,
                        &generic_params,
                        used_type_vars,
                    )?;

                    let (optional, default_value, final_field_type, reject_null) =
                        resolve_field_optionality(
                            schema_codegen::FieldWireFacts::of(field),
                            schema,
                            direction,
                            field_type,
                        );

                    let (sanitized, alias) =
                        sanitize_field_name_with_alias(field.name(), field.serde_name());
                    fields.push(templates::Field {
                        name: sanitized,
                        type_annotation: final_field_type,
                        description: Some(field.description().to_string()),
                        deprecation_note: field.deprecation().map(|d| d.message()),
                        optional,
                        default_value,
                        alias,

                        is_partial: is_partial_field(field),

                        reject_null,
                    });
                }
            }
            schema_codegen::Shape::Unit => {
                // Unit variant - only the discriminator field is needed
            }
        }

        // Generate the variant class
        let variant_template = templates::DataClass {
            name: variant_class_name,
            description: Some(variant.description().to_string()),
            fields,
            is_tuple: false,
            is_generic,
            generic_params: generic_params.clone(),
            flattened_groups: variant_flattened_groups(variant, schema),
        };

        variant_class_definitions.push(variant_template.render());
    }

    // Generate the discriminated union
    let union_variants: Vec<templates::UnionVariant> = enum_def
        .variants
        .iter()
        .enumerate()
        .map(|(i, variant)| {
            let variant_class_name = format!("{}{}", enum_name, to_pascal_case(variant.name()));
            let full_type_annotation = &union_variant_names[i];

            templates::UnionVariant {
                name: variant.name().to_string(),
                type_annotation: full_type_annotation.clone(),
                base_name: variant_class_name,
                description: Some(variant.description().to_string()),
            }
        })
        .collect();

    let union_template = templates::UnionClass {
        name: enum_name.clone(),
        description: Some(enum_def.description().to_string()),
        variants: union_variants,
        discriminator_field: tag.to_string(),
        is_generic,
        generic_params: generic_params.clone(),
    };

    let forward_compatible = enum_def.open || enum_def.variants.iter().any(|v| v.other);
    let union_definition = if forward_compatible {
        render_forward_compatible_tagged_union(
            enum_def,
            &enum_name,
            &union_template.variants,
            tag,
            &generic_params,
            class_names,
        )
    } else {
        union_template.render()
    };

    // Combine all parts
    let mut result = String::new();

    // Add variant classes
    result.push_str(&variant_class_definitions.join("\n\n"));
    if !result.is_empty() {
        result.push_str("\n\n");
    }

    // Add union definition
    result.push_str(&union_definition);
    result.push_str("\n\n");

    // If generic, make RootModel class generic to enable subscription
    let generic_inherits = if !generic_params.is_empty() {
        format!(", Generic[{}]", generic_params.join(", "))
    } else {
        String::new()
    };

    // Patch class header to include Generic inheritance and subscription support
    // Replace the class header in-place
    let header = format!("class {enum_name}(RootModel[{enum_name}Variants])");
    let replacement =
        format!("class {enum_name}(RootModel[{enum_name}Variants]{generic_inherits})");
    let result = if forward_compatible {
        result
    } else {
        result.replace(&header, &replacement)
    };
    let mut result = result;
    if !forward_compatible && !generic_inherits.is_empty() {
        // Add __class_getitem__ passthrough for runtime convenience
        let inject = "\n    def __class_getitem__(cls, params):\n        return cls\n".to_string();
        // Insert after class docstring or after class line
        if let Some(pos) = result.find(&replacement) {
            if let Some(nl) = result[pos..].find('\n') {
                let insert_at = pos + nl + 1;
                result.insert_str(insert_at, &inject);
            }
        }
    }

    Ok((result, union_variant_names))
}

fn render_untagged_enum(
    enum_def: &reflectapi_schema::Enum,
    schema: &Schema,
    implemented_types: &BTreeMap<String, String>,
    class_names: &BTreeMap<String, String>,
    used_type_vars: &mut BTreeSet<String>,
) -> anyhow::Result<String> {
    let direction = schema_codegen::Direction::of(schema, &enum_def.name);
    let enum_name = python_class_name(&enum_def.name, class_names);
    let mut variant_classes = Vec::new();
    let mut union_variants = Vec::new();

    // Collect active generic parameter names for this enum
    let generic_params: Vec<String> = infer_enum_generic_params(enum_def, schema);

    // Track used generic type variables
    for generic in &generic_params {
        used_type_vars.insert(generic.clone());
    }

    let parametrize = |class_name: &str| {
        if generic_params.is_empty() {
            class_name.to_string()
        } else {
            format!("{class_name}[{}]", generic_params.join(", "))
        }
    };

    // Process each variant to create separate classes (without discriminator fields)
    for variant in &enum_def.variants {
        let variant_class_name = format!("{}{}", enum_name, variant.name());
        let mut fields = Vec::new();

        // Add variant-specific fields (no discriminator field for untagged)
        match schema_codegen::Shape::of(&variant.fields) {
            schema_codegen::Shape::Struct(named_fields) => {
                for field in named_fields {
                    let field_type = type_ref_to_python_type(
                        &field.type_ref,
                        schema,
                        implemented_types,
                        class_names,
                        &generic_params,
                        used_type_vars,
                    )?;
                    let (optional, default_value, final_field_type, reject_null) =
                        resolve_field_optionality(
                            schema_codegen::FieldWireFacts::of(field),
                            schema,
                            direction,
                            field_type,
                        );

                    let (sanitized, alias) =
                        sanitize_field_name_with_alias(field.name(), field.serde_name());
                    fields.push(templates::Field {
                        name: sanitized,
                        type_annotation: final_field_type,
                        description: Some(field.description().to_string()),
                        deprecation_note: field.deprecation().map(|d| d.message()),
                        optional,
                        default_value,
                        alias,

                        is_partial: is_partial_field(field),

                        reject_null,
                    });
                }
            }
            shape @ (schema_codegen::Shape::Unit
            | schema_codegen::Shape::Newtype(_)
            | schema_codegen::Shape::Tuple(_)) => {
                // serde writes these variants without a wrapper object: a
                // newtype as its inner value, a tuple as an array, a unit as null.
                let root_type = match shape {
                    schema_codegen::Shape::Newtype(field) => type_ref_to_python_type(
                        &field.type_ref,
                        schema,
                        implemented_types,
                        class_names,
                        &generic_params,
                        used_type_vars,
                    )?,
                    schema_codegen::Shape::Tuple([]) => "tuple[()]".to_string(),
                    schema_codegen::Shape::Tuple(fields) => {
                        let field_types = fields
                            .iter()
                            .map(|field| {
                                type_ref_to_python_type(
                                    &field.type_ref,
                                    schema,
                                    implemented_types,
                                    class_names,
                                    &generic_params,
                                    used_type_vars,
                                )
                            })
                            .collect::<anyhow::Result<Vec<_>>>()?;
                        format!("tuple[{}]", field_types.join(", "))
                    }
                    schema_codegen::Shape::Unit | schema_codegen::Shape::Struct(_) => {
                        "None".to_string()
                    }
                };
                // Pydantic only accepts a generic RootModel when its type
                // parameters are declared; `root` stays a lazy annotation so
                // forward references resolve at model_rebuild().
                let bases = if generic_params.is_empty() {
                    "RootModel".to_string()
                } else {
                    format!("RootModel[Any], Generic[{}]", generic_params.join(", "))
                };
                variant_classes.push(format!(
                    "class {variant_class_name}({bases}):\n    model_config = ConfigDict(defer_build=True)\n    root: {root_type}\n"
                ));
                union_variants.push(templates::UnionVariant {
                    name: variant.name().to_string(),
                    type_annotation: parametrize(&variant_class_name),
                    base_name: variant_class_name,
                    description: Some(variant.description().to_string()),
                });
                continue;
            }
        }

        // Generate the variant class (without discriminator)
        let variant_template = templates::DataClass {
            name: variant_class_name.clone(),
            description: Some(variant.description().to_string()),
            fields,
            is_tuple: false,
            is_generic: !generic_params.is_empty(),
            generic_params: generic_params.clone(),
            flattened_groups: Vec::new(),
        };

        variant_classes.push(variant_template.render());
        union_variants.push(templates::UnionVariant {
            name: variant.name().to_string(),
            type_annotation: parametrize(&variant_class_name),
            base_name: variant_class_name.clone(),
            description: Some(variant.description().to_string()),
        });
    }

    // Generate the union type alias (without Field discriminator)
    let union_template = templates::UntaggedUnionClass {
        name: enum_name.clone(),
        description: Some(enum_def.description().to_string()),
        variants: union_variants,
        generic_params: generic_params.clone(),
    };
    let union_definition = union_template.render();

    // Combine all parts
    let mut result = variant_classes.join("\n\n");
    if !result.is_empty() {
        result.push_str("\n\n");
    }
    result.push_str(&union_definition);

    // Untagged enums - variants serialize directly to their values

    Ok(result)
}

// OneOf types don't exist in the current schema - this was removed

fn render_function(
    function: &Function,
    schema: &Schema,
    implemented_types: &BTreeMap<String, String>,
    class_names: &BTreeMap<String, String>,
) -> anyhow::Result<templates::Function> {
    let input_type = if let Some(input_type) = function.input_type.as_ref() {
        type_ref_to_python_type_simple(input_type, schema, implemented_types, class_names, &[])?
    } else {
        "None".to_string()
    };

    let (output_type, stream_item_type) = match &function.output_type {
        OutputType::Complete {
            output_type: Some(output_type),
        } => (
            type_ref_to_python_type_simple(
                output_type,
                schema,
                implemented_types,
                class_names,
                &[],
            )?,
            None,
        ),
        OutputType::Complete { output_type: None } => ("Any".to_string(), None),
        OutputType::Stream { item_type } => {
            let item_py = type_ref_to_python_type_simple(
                item_type,
                schema,
                implemented_types,
                class_names,
                &[],
            )?;
            (item_py.clone(), Some(item_py))
        }
    };

    let error_type = if let Some(error_type) = function.error_type.as_ref() {
        Some(type_ref_to_python_type_simple(
            error_type,
            schema,
            implemented_types,
            class_names,
            &[],
        )?)
    } else {
        None
    };

    // Compute headers type if the function specifies input headers
    let headers_type = if let Some(headers_ref) = function.input_headers.as_ref() {
        Some(type_ref_to_python_type_simple(
            headers_ref,
            schema,
            implemented_types,
            class_names,
            &[],
        )?)
    } else {
        None
    };

    let response_headers_type = if let Some(response_headers) = function.response_headers.as_ref() {
        Some(type_ref_to_python_type_simple(
            response_headers,
            schema,
            implemented_types,
            class_names,
            &[],
        )?)
    } else {
        None
    };

    // Extract path parameters from input type
    let path_params = extract_path_parameters(&function.path)?;

    // Combine base path with function name (like TypeScript and Rust generators do)
    let path = if function.path.is_empty() {
        format!("/{}", function.name)
    } else {
        format!("{}/{}", function.path, function.name)
    };

    // Check if input type is a primitive type
    let is_input_primitive = if let Some(input_type_ref) = &function.input_type {
        is_primitive_type(&input_type_ref.name)
    } else {
        false
    };

    // Determine if we need a body parameter
    let has_body = function.input_type.is_some();

    Ok(templates::Function {
        name: safe_python_identifier_with_context(
            &to_snake_case(&function.name),
            IdentifierContext::Method,
        ),
        original_name: None, // Will be set later if this function is nested
        description: Some(function.description().to_string()),
        method: "POST".to_string(),
        path,
        input_type,
        headers_type,
        output_type,
        error_type,
        response_headers_type,
        path_params,
        has_body,
        is_input_primitive,
        deprecation_note: function.deprecation().map(|d| d.message()),
        stream_item_type,
    })
}

// Extract path parameters from function definition
fn extract_path_parameters(path: &str) -> anyhow::Result<Vec<templates::Parameter>> {
    let mut path_params = Vec::new();

    // Extract path parameters by finding {param_name} patterns in the path
    let mut in_param = false;
    let mut current_param = String::new();

    for ch in path.chars() {
        match ch {
            '{' => {
                in_param = true;
                current_param.clear();
            }
            '}' => {
                if in_param && !current_param.is_empty() {
                    path_params.push(templates::Parameter {
                        name: to_snake_case(&current_param),
                        raw_name: current_param.clone(),
                        type_annotation: "str".to_string(), // Default to string for path params
                        description: Some(format!("Path parameter: {current_param}")),
                    });
                }
                in_param = false;
                current_param.clear();
            }
            _ => {
                if in_param {
                    current_param.push(ch);
                }
            }
        }
    }

    Ok(path_params)
}

// Check if a type name represents a primitive type
fn is_primitive_type(type_name: &str) -> bool {
    matches!(
        type_name,
        "u8" | "u16"
            | "u32"
            | "u64"
            | "u128"
            | "usize"
            | "i8"
            | "i16"
            | "i32"
            | "i64"
            | "i128"
            | "isize"
            | "f32"
            | "f64"
            | "bool"
            | "String"
            | "std::string::String"
            | "str"
            | "char"
    )
}

// Ensure a name is a valid Python identifier and doesn't conflict with reserved words
/// Context for Python identifier safety checks
#[derive(Debug, Clone, Copy)]
enum IdentifierContext {
    General, // Class names, variable names, etc.
    Method,  // Method names within classes
}

fn safe_python_identifier(name: &str) -> String {
    safe_python_identifier_with_context(name, IdentifierContext::General)
}

fn safe_python_identifier_with_context(name: &str, context: IdentifierContext) -> String {
    // Python reserved keywords that cannot be used as identifiers
    const PYTHON_KEYWORDS: &[&str] = &[
        "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class",
        "continue", "def", "del", "elif", "else", "except", "finally", "for", "from", "global",
        "if", "import", "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return",
        "try", "while", "with", "yield",
    ];

    // Python built-in functions - full list for general identifiers
    const PYTHON_BUILTINS: &[&str] = &[
        "abs",
        "all",
        "any",
        "ascii",
        "bin",
        "bool",
        "bytes",
        "callable",
        "chr",
        "classmethod",
        "compile",
        "complex",
        "delattr",
        "dict",
        "dir",
        "divmod",
        "enumerate",
        "eval",
        "exec",
        "filter",
        "float",
        "format",
        "frozenset",
        "getattr",
        "globals",
        "hasattr",
        "hash",
        "help",
        "hex",
        "id",
        "input",
        "int",
        "isinstance",
        "issubclass",
        "iter",
        "len",
        "list",
        "locals",
        "map",
        "max",
        "memoryview",
        "min",
        "next",
        "object",
        "oct",
        "open",
        "ord",
        "pow",
        "print",
        "property",
        "range",
        "repr",
        "reversed",
        "round",
        "set",
        "setattr",
        "slice",
        "sorted",
        "staticmethod",
        "str",
        "sum",
        "super",
        "tuple",
        "type",
        "vars",
        "zip",
    ];

    // Problematic built-ins that should be avoided even in method contexts
    const PROBLEMATIC_BUILTINS: &[&str] =
        &["type", "super", "property", "classmethod", "staticmethod"];

    // Common Pydantic/typing names to avoid
    const PYDANTIC_NAMES: &[&str] = &[
        "BaseModel",
        "Field",
        "validator",
        "root_validator",
        "Config",
        "model_config",
        "model_fields",
        "model_validator",
        "model_serializer",
    ];

    let mut result = name.to_string();

    // Replace invalid characters with underscores
    result = result
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();

    // Ensure it starts with a letter or underscore
    if !result.is_empty() && result.chars().next().unwrap().is_ascii_digit() {
        result = format!("_{result}");
    }

    let needs_suffix = match context {
        IdentifierContext::General => {
            PYTHON_KEYWORDS.contains(&result.as_str())
                || PYDANTIC_NAMES.contains(&result.as_str())
                || (PYTHON_BUILTINS.contains(&result.as_str()) && result.as_str() != "id")
        }
        IdentifierContext::Method => {
            PYTHON_KEYWORDS.contains(&result.as_str())
                || PYDANTIC_NAMES.contains(&result.as_str())
                || PROBLEMATIC_BUILTINS.contains(&result.as_str())
        }
    };

    if needs_suffix {
        result = format!("{result}_");
    }

    result
}

// Utility functions for string case conversion
fn to_snake_case(s: &str) -> String {
    // Replace dots and hyphens with underscores
    let normalized = s.replace(['.', '-'], "_");

    let mut result = String::new();
    let chars = normalized.chars();

    for ch in chars {
        if ch.is_uppercase() && !result.is_empty() && !result.ends_with('_') {
            result.push('_');
        }
        result.push(ch.to_lowercase().next().unwrap_or(ch));
    }

    result
}

fn to_pascal_case(s: &str) -> String {
    // First, replace Rust/module separators and any other invalid Python
    // identifier characters with `_`.
    let normalized: String = s
        .replace("::", "_")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();

    let mut result = normalized
        .split('_')
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                None => String::new(),
                Some(first) => first.to_uppercase().chain(chars).collect(),
            }
        })
        .collect::<String>();
    if result.is_empty() {
        result.push('_');
    }
    if result.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        result.insert(0, '_');
    }
    result
}

/// Produce a unique flat Python class name from a potentially-qualified Rust
/// type name.
///
/// For qualified names (containing `::`), ALL segments are joined into a
/// single PascalCase identifier to guarantee uniqueness across namespaces.
/// For example: `"reflectapi_demo::tests::serde::Offer"` → `"ReflectapiDemoTestsSerdeOffer"`.
///
/// For type *references* (in annotations), use [`type_name_to_python_ref`]
/// instead, which produces a dotted path like `reflectapi_demo.tests.serde.Offer`.
/// Maximum class name length before truncation with hash suffix.
const MAX_CLASS_NAME_LEN: usize = 80;

fn maybe_destutter_pascal_parts(pascal_parts: &[String]) -> String {
    let mut result_parts: Vec<&str> = Vec::new();

    if pascal_parts.len() >= 2 {
        let leaf = pascal_parts.last().unwrap();
        for (i, part) in pascal_parts.iter().enumerate() {
            if i + 1 == pascal_parts.len() {
                result_parts.push(part);
            } else if i + 1 == pascal_parts.len() - 1 && leaf.starts_with(part.as_str()) {
                continue;
            } else {
                result_parts.push(part);
            }
        }
    } else {
        result_parts = pascal_parts.iter().map(|s| s.as_str()).collect();
    }

    result_parts.join("")
}

fn finalize_class_name(original_name: &str, raw: String) -> String {
    if raw.len() > MAX_CLASS_NAME_LEN {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};

        let mut hasher = DefaultHasher::new();
        original_name.hash(&mut hasher);
        let hash_full = format!("{:016x}", hasher.finish());
        let hash = &hash_full[..8];
        let truncated = &raw[..MAX_CLASS_NAME_LEN - 9];
        format!("{truncated}_{hash}")
    } else {
        raw
    }
}

fn build_flat_python_class_name(original_name: &str, remove_stutter: bool) -> String {
    let raw = if original_name.contains("::") {
        let parts: Vec<&str> = original_name.split("::").collect();
        let pascal_parts: Vec<String> = parts.iter().map(|part| to_pascal_case(part)).collect();

        if remove_stutter {
            maybe_destutter_pascal_parts(&pascal_parts)
        } else {
            pascal_parts.join("")
        }
    } else if original_name.contains('.') {
        let pos = original_name.rfind('.').unwrap();
        improve_class_name_part(&original_name[pos + 1..])
    } else {
        improve_class_name_part(original_name)
    };

    finalize_class_name(original_name, raw)
}

fn build_python_class_name_map<'a>(
    type_names: impl IntoIterator<Item = &'a str>,
) -> BTreeMap<String, String> {
    let candidates: Vec<(String, String, String)> = type_names
        .into_iter()
        .map(|type_name| {
            (
                type_name.to_string(),
                build_flat_python_class_name(type_name, false),
                build_flat_python_class_name(type_name, true),
            )
        })
        .collect();

    let mut preferred_counts: BTreeMap<String, usize> = BTreeMap::new();
    for (_, _, preferred_name) in &candidates {
        *preferred_counts.entry(preferred_name.clone()).or_default() += 1;
    }

    candidates
        .into_iter()
        .map(|(type_name, fallback_name, preferred_name)| {
            let chosen_name = if preferred_counts.get(&preferred_name) == Some(&1) {
                preferred_name
            } else {
                fallback_name
            };
            (type_name, chosen_name)
        })
        .collect()
}

fn python_class_name(type_name: &str, class_names: &BTreeMap<String, String>) -> String {
    class_names
        .get(type_name)
        .cloned()
        .unwrap_or_else(|| build_flat_python_class_name(type_name, true))
}

/// Convert a fully-qualified Rust type name to a dotted Python reference.
///
/// Namespace segments become module components, while the class leaf comes
/// from the same resolved class-name map used to render the actual Pydantic
/// class. This keeps references aligned with de-stuttering, collision fallback,
/// and long-name hash truncation.
///
/// Example: `"billing::ProductDetailItem"` → `"billing.ProductDetailItem"`.
fn type_name_to_python_ref(original_name: &str, class_names: &BTreeMap<String, String>) -> String {
    let parts: Vec<&str> = original_name.split("::").collect();
    if parts.len() <= 1 {
        // No namespace — just return the PascalCase leaf.
        return python_class_name(original_name, class_names);
    }
    // Namespace segments keep their original casing. The leaf should match a
    // public alias exposed by that namespace module, not necessarily the flat
    // implementation class name.
    let namespace_parts = &parts[..parts.len() - 1];
    let leaf = parts.last().unwrap();
    let mut dotted_parts: Vec<String> = namespace_parts
        .iter()
        .map(|p| safe_python_module_segment(p))
        .collect();
    let class_name = python_class_name(original_name, class_names);
    let rust_leaf_alias = improve_class_name_part(leaf);
    let leaf_alias = if class_name.ends_with(&to_pascal_case(leaf)) {
        rust_leaf_alias
    } else {
        let namespace_path = namespace_parts
            .iter()
            .map(|part| (*part).to_string())
            .collect::<Vec<_>>();
        let flat_prefix = flat_namespace_prefix(&namespace_path);
        if class_name.starts_with(&flat_prefix) {
            class_name[flat_prefix.len()..].to_string()
        } else {
            class_name
        }
    };
    dotted_parts.push(leaf_alias);
    dotted_parts.join(".")
}

/// Improve a single part of a class name
fn improve_class_name_part(name_part: &str) -> String {
    let pascal_name = to_pascal_case(name_part);

    // Define transformation rules as patterns
    let transformations = [
        // Remove common Rust std prefixes to make Python names cleaner
        ("StdOption", ""),
        ("StdVec", ""),
        ("StdResult", "Result"),
        ("StdTuple", "Tuple"),
        ("StdCollectionsHashMap", "HashMap"),
        ("StdCollectionsBTreeMap", "BTreeMap"),
        // Handle namespace prefixes
        ("Crate::", ""),
        ("Self::", ""),
    ];

    let mut improved = pascal_name.clone();

    // Apply prefix removals
    for (prefix, replacement) in &transformations {
        if improved.starts_with(prefix) {
            improved = format!("{}{}", replacement, &improved[prefix.len()..]);
            break;
        }
    }

    // Special case: handle compound names more intelligently
    // "InputPet" -> "Pet" (if "input" is in the name, keep as "InputPet")
    // "OutputPet" -> "Pet" (if "output" is in the name, keep as "OutputPet")
    // "KindDog" -> "KindDog" (keep compound enum variants)

    // Apply more intelligent name shortening
    let intelligent_shortenings = [
        // Remove redundant suffixes but keep meaningful ones
        ("OptionOption", "Option"),
        ("VecVec", "Vec"),
        ("ResultResult", "Result"),
        ("StringString", "String"),
    ];

    for (pattern, replacement) in &intelligent_shortenings {
        if improved.ends_with(pattern) {
            let prefix_len = improved.len() - pattern.len();
            improved = format!("{}{}", &improved[..prefix_len], replacement);
            break;
        }
    }

    // Clean up any remaining double patterns
    improved = improved.replace("__", "_").replace('_', "");

    // Ensure proper Pascal case
    if let Some(first_char) = improved.chars().next() {
        if first_char.is_lowercase() {
            let mut chars = improved.chars();
            chars.next();
            improved = format!("{}{}", first_char.to_uppercase(), chars.collect::<String>());
        }
    }

    // If we ended up with an empty string, return a default
    if improved.is_empty() {
        return "UnknownType".to_string();
    }

    improved
}

fn to_screaming_snake_case(s: &str) -> String {
    to_snake_case(s).to_uppercase()
}

/// Pydantic v2 methods that we must not shadow with a field of the
/// same name. If a user has a field named exactly one of these on the
/// wire, we have to rename the Python attribute and carry the wire
/// name as an alias. The `model_` prefix conflict more broadly is
/// silenced via `protected_namespaces=()` in the generated
/// ConfigDict — that's the lighter-touch fix for the
/// `model_<anything>` namespace; this list is the heavier-touch fix
/// for names that would also shadow real methods at the instance level.
fn is_pydantic_method_name(name: &str) -> bool {
    matches!(
        name,
        "model_dump"
            | "model_dump_json"
            | "model_validate"
            | "model_validate_json"
            | "model_validate_strings"
            | "model_construct"
            | "model_copy"
            | "model_rebuild"
            | "model_json_schema"
            | "model_parametrized_name"
            | "model_post_init"
            | "model_config"
            | "model_fields"
            | "model_fields_set"
            | "model_extra"
            | "model_computed_fields"
            // Deprecated-but-still-present BaseModel methods that
            // Pydantic v2 warns about when a field shadows them.
            | "schema"
            | "schema_json"
            | "json"
            | "dict"
            | "parse_obj"
            | "parse_raw"
            | "parse_file"
            | "from_orm"
            | "construct"
            | "copy"
            | "validate"
            | "update_forward_refs"
    )
}

fn sanitize_field_name_with_alias(name: &str, serde_name: &str) -> (String, Option<String>) {
    let snake_case = to_snake_case(name);
    let sanitized = safe_python_identifier(&snake_case);

    // Strip leading underscores - Pydantic v2 treats _-prefixed fields as private
    let sanitized = sanitized.trim_start_matches('_').to_string();
    let mut sanitized = if sanitized.is_empty() {
        // Edge case: name was all underscores
        "field".to_string()
    } else {
        sanitized
    };

    // If the field exact-matches a Pydantic v2 method/attribute name,
    // shadowing it at the instance level breaks `.model_dump_json()`
    // and friends. Suffix with `_` so the field is reachable as
    // `obj.model_dump_json_` while the wire name (`model_dump_json`)
    // continues to round-trip via the alias.
    if is_pydantic_method_name(&sanitized) {
        sanitized.push('_');
    }

    // The wire name (serde_name) is what goes over JSON.
    // We need an alias whenever the Python field name differs from the wire name.
    let wire_name = serde_name;
    if sanitized != wire_name {
        (sanitized, Some(wire_name.to_string()))
    } else {
        (sanitized, None)
    }
}

/// Map external/undefined types to sensible Python equivalents
/// Uses typing.Annotated to provide rich metadata like TypeScript comments
/// Last-resort fallback for types not in the static mapping and not in the schema.
/// Wraps unknown types in Annotated[Any, ...] so the generated code is still valid Python.
fn map_external_type_to_python(type_name: &str) -> String {
    format!("Annotated[Any, \"External type: {type_name}\"]")
}

// Type substitution function - handles TypeReference to Python type conversion
/// A type argument as Python writes it: a type, or a const generic's value as a literal.
fn type_arg_to_python_type(
    argument: &TypeArgument,
    schema: &Schema,
    implemented_types: &BTreeMap<String, String>,
    class_names: &BTreeMap<String, String>,
    active_generics: &[String],
    used_type_vars: &mut BTreeSet<String>,
) -> anyhow::Result<String> {
    match argument {
        TypeArgument::Type(type_ref) => type_ref_to_python_type(
            type_ref,
            schema,
            implemented_types,
            class_names,
            active_generics,
            used_type_vars,
        ),
        TypeArgument::Const(value) => Ok(value.to_string()),
        _ => anyhow::bail!("a type argument this generator doesn't know: {argument:?}"),
    }
}

fn type_ref_to_python_type(
    type_ref: &TypeReference,
    schema: &Schema,
    implemented_types: &BTreeMap<String, String>,
    class_names: &BTreeMap<String, String>,
    active_generics: &[String],
    used_type_vars: &mut BTreeSet<String>,
) -> anyhow::Result<String> {
    // Check if this is an active generic parameter first
    if active_generics.contains(&type_ref.name) {
        used_type_vars.insert(type_ref.name.clone());
        return Ok(type_ref.name.clone());
    }

    // A length range (`reflectapi::Bounded<T, MIN, MAX>`, a fixed-size array):
    // the collection with Pydantic's length checks, so building a request with
    // another length fails before it is sent. `len(str)` counts code points,
    // as Rust counts chars.
    if let Some(bounds) = super::schema::length_bounds(type_ref) {
        // A fixed-size array is the collection itself: render its fallback.
        let collection = match bounds.inner {
            Some(inner) => Some(inner.clone()),
            None => type_ref
                .fallback_once(schema.input_types())
                .or_else(|| type_ref.fallback_once(schema.output_types())),
        };
        if let Some(collection) = collection {
            let rendered = type_ref_to_python_type(
                &collection,
                schema,
                implemented_types,
                class_names,
                active_generics,
                used_type_vars,
            )?;
            // Pydantic rejects length constraints on a type it can't measure.
            return Ok(match bounds.kind {
                Some(_) => bounded_python_type(&rendered, bounds.min, bounds.max),
                None => rendered,
            });
        }
    }

    // 1. FIRST: Check if this type has a direct mapping to a built-in Python type
    if let Some(python_type) = implemented_types.get(&type_ref.name) {
        if type_ref.arguments.is_empty() {
            return Ok(python_type.clone());
        }

        // Note on `Vec<u8>`: serde's *default* JSON representation is
        // a JSON array of integers, **not** a base64-encoded string.
        // Rendering it as Python `bytes` would force users to base64-
        // encode their data manually and confuse Pydantic's validator
        // (which expects a base64 string for `bytes`). The
        // base64-encoded form requires the user to opt in on the Rust
        // side via the `serde_bytes` crate, which surfaces as a
        // different schema type entirely. Until that's modelled
        // explicitly we keep `Vec<u8>` as `list[int]` — matches what
        // the wire actually carries.

        if python_type_mappings()
            .get(type_ref.name.as_str())
            .map(|m| m.ignore_type_arguments)
            .unwrap_or(false)
        {
            return Ok(python_type.clone());
        }

        // Handle generic types with arguments
        let mut result = python_type.clone();

        // Get type parameter names for substitution (e.g., "T", "K", "V")
        let type_params = get_type_parameters(&type_ref.name);

        // Only substitute if we have known generic type parameters
        if !type_params.is_empty() {
            for (param, arg) in type_params.iter().zip(type_ref.arguments.iter()) {
                let resolved_arg = type_arg_to_python_type(
                    arg,
                    schema,
                    implemented_types,
                    class_names,
                    active_generics,
                    used_type_vars,
                )?;
                // Safe token replacement: only replace whole word boundaries
                // This prevents replacing "T" in "DateTime" or partial matches
                result = safe_replace_generic_param(&result, param, &resolved_arg);
            }
        } else if !type_ref.arguments.is_empty() {
            // Regular generic type - add arguments as bracket notation
            let arg_types: Result<Vec<String>, _> = type_ref
                .arguments
                .iter()
                .map(|arg| {
                    type_arg_to_python_type(
                        arg,
                        schema,
                        implemented_types,
                        class_names,
                        active_generics,
                        used_type_vars,
                    )
                })
                .collect();
            let arg_types = arg_types?;
            result = format!("{}[{}]", result, arg_types.join(", "));
        }

        return Ok(result);
    }

    // 2. SECOND: Check for fallback types BEFORE checking if it's a user-defined type
    // This is the key fix - prioritize fallback resolution over schema type generation
    if let Some(fallback_type_ref) = type_ref
        .fallback_once(schema.input_types())
        .or_else(|| type_ref.fallback_once(schema.output_types()))
    {
        // If a fallback exists, resolve it recursively
        return type_ref_to_python_type(
            &fallback_type_ref,
            schema,
            implemented_types,
            class_names,
            active_generics,
            used_type_vars,
        );
    }

    if !type_ref.arguments.is_empty() {
        if let Some(Type::Struct(struct_def)) = schema.get_type(&type_ref.name) {
            if !struct_def.parameters.is_empty()
                && struct_def.fields().any(|field| field.flattened())
            {
                return Ok(concrete_type_ref_name(type_ref));
            }
        }
    }

    // 3. THIRD: Only after checking fallbacks, check if it's a user-defined type in the schema
    if let Some(type_def) = schema.get_type(&type_ref.name) {
        // A newtype or one-field transparent struct is written as its field,
        // unless it's a distinct type written as a `NewType`.
        if let reflectapi_schema::Type::Struct(struct_def) = type_def {
            let new_type =
                distinct_new_type_base(struct_def, schema, implemented_types, class_names)?;
            if let Some(inner_field) =
                schema_codegen::wrapped_field(struct_def).filter(|_| new_type.is_none())
            {
                let substitutions = struct_def
                    .parameters
                    .iter()
                    .zip(&type_ref.arguments)
                    .map(|(parameter, argument)| (parameter.name.clone(), argument.clone()))
                    .collect();
                return type_ref_to_python_type(
                    &substitute_type_params(&inner_field.type_ref, &substitutions),
                    schema,
                    implemented_types,
                    class_names,
                    active_generics,
                    used_type_vars,
                );
            }
        }

        // Use dotted namespace path for type references (e.g. "mod::Sub::Ty" → "mod.Sub.Ty")
        let base_type = type_name_to_python_ref(&type_ref.name, class_names);

        // Handle generic types with arguments - follow TypeScript pattern
        if !type_ref.arguments.is_empty() {
            // Now that we're properly implementing generic variant classes,
            // we can remove the inline union generation and let the regular path handle it

            // Convert all arguments to Python types
            let arg_types: Result<Vec<String>, _> = type_ref
                .arguments
                .iter()
                .map(|arg| {
                    type_arg_to_python_type(
                        arg,
                        schema,
                        implemented_types,
                        class_names,
                        active_generics,
                        used_type_vars,
                    )
                })
                .collect();
            let arg_types = arg_types?;

            // Always use bracket notation for generic types
            // Never do string replacement in the type name itself
            return Ok(format!("{}[{}]", base_type, arg_types.join(", ")));
        }

        return Ok(base_type);
    }

    // 4. FINAL: Final fallback for undefined external types - try to map to sensible Python types
    let fallback_type = map_external_type_to_python(&type_ref.name);
    Ok(fallback_type)
}

// Wrapper for backwards compatibility - doesn't track TypeVars
/// `Annotated[inner, Field(min_length=MIN, max_length=MAX)]`, leaving out a
/// zero `min_length`.
fn bounded_python_type(inner: &str, min: u64, max: u64) -> String {
    let mut limits = Vec::new();
    if min != 0 {
        limits.push(format!("min_length={min}"));
    }
    limits.push(format!("max_length={max}"));
    format!("Annotated[{inner}, Field({})]", limits.join(", "))
}

fn type_ref_to_python_type_simple(
    type_ref: &TypeReference,
    schema: &Schema,
    implemented_types: &BTreeMap<String, String>,
    class_names: &BTreeMap<String, String>,
    active_generics: &[String],
) -> anyhow::Result<String> {
    let mut unused_type_vars = BTreeSet::new();
    type_ref_to_python_type(
        type_ref,
        schema,
        implemented_types,
        class_names,
        active_generics,
        &mut unused_type_vars,
    )
}

// Get type parameter names for a given type
fn get_type_parameters(type_name: &str) -> Vec<&'static str> {
    match type_name {
        "std::boxed::Box" => vec!["T"],
        "std::sync::Arc" => vec!["T"],
        "std::rc::Rc" => vec!["T"],
        "std::vec::Vec" => vec!["T"],
        "std::option::Option" => vec!["T"],
        "reflectapi::Option" => vec!["T"],
        "std::collections::HashMap" => vec!["K", "V"],
        "std::collections::BTreeMap" => vec!["K", "V"],
        "indexmap::IndexMap" => vec!["K", "V"],
        "std::result::Result" => vec!["T", "E"],
        _ => vec![],
    }
}

/// Safely replace generic parameter in a type string using word boundaries.
/// This prevents replacing partial matches like "T" in "DateTime".
fn safe_replace_generic_param(type_str: &str, param: &str, replacement: &str) -> String {
    let mut result = String::new();
    let chars: Vec<char> = type_str.chars().collect();
    let param_chars: Vec<char> = param.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        // Check if we can match the parameter at this position
        if i + param_chars.len() <= chars.len() {
            let slice: Vec<char> = chars[i..i + param_chars.len()].to_vec();
            if slice == param_chars {
                // Check word boundaries: ensure it's not part of a larger identifier
                let prev_is_boundary =
                    i == 0 || !chars[i - 1].is_alphanumeric() && chars[i - 1] != '_';
                let next_is_boundary = i + param_chars.len() == chars.len()
                    || (!chars[i + param_chars.len()].is_alphanumeric()
                        && chars[i + param_chars.len()] != '_');

                if prev_is_boundary && next_is_boundary {
                    // Safe to replace - this is a whole word match
                    result.push_str(replacement);
                    i += param_chars.len();
                    continue;
                }
            }
        }

        // No match or not a word boundary - copy the character
        result.push(chars[i]);
        i += 1;
    }

    result
}

fn build_implemented_types() -> BTreeMap<String, String> {
    let mut types = BTreeMap::new();

    for (&name, mapping) in python_type_mappings() {
        types.insert(name.to_string(), mapping.type_hint.to_string());
    }

    // Compatibility fallback for legacy/unannotated schemas that use
    // mangled Python class names instead of qualified Rust type names.
    types.insert("StdNumNonZeroU32".to_string(), "int".to_string());
    types.insert("StdNumNonZeroU64".to_string(), "int".to_string());
    types.insert("StdNumNonZeroI32".to_string(), "int".to_string());
    types.insert("StdNumNonZeroI64".to_string(), "int".to_string());
    types.insert("RustDecimalDecimal".to_string(), "str".to_string());

    types
}

// Helper functions for templates

fn format_python_code(code: &str) -> anyhow::Result<String> {
    let mut ruff = std::process::Command::new("ruff");
    ruff.args(["format", "--stdin-filename", "generated.py", "-"]);
    match super::format_with([&mut ruff], code.to_string()) {
        Ok(formatted) => Ok(ensure_final_newline(formatted)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(basic_python_format(code)),
        Err(err) => Err(anyhow::anyhow!(
            "failed to format generated Python code with `ruff format`: {err}\n\
             Fix Ruff or pass `--format=false` to skip external formatting."
        )),
    }
}

fn basic_python_format(code: &str) -> String {
    let mut lines: Vec<String> = code.lines().map(|s| s.to_string()).collect();

    // Remove trailing whitespace from each line
    for line in &mut lines {
        *line = line.trim_end().to_string();
    }

    // Remove excessive blank lines (more than 2 consecutive)
    let mut formatted_lines = Vec::new();
    let mut blank_count = 0;

    for line in lines {
        if line.trim().is_empty() {
            blank_count += 1;
            if blank_count <= 2 {
                formatted_lines.push(line);
            }
        } else {
            blank_count = 0;
            formatted_lines.push(line);
        }
    }

    ensure_final_newline(formatted_lines.join("\n"))
}

fn ensure_final_newline(mut code: String) -> String {
    if !code.ends_with('\n') {
        code.push('\n');
    }
    code
}

// Utility function to sanitize descriptions for safe inclusion in triple-quoted strings
fn sanitize_description(desc: &str) -> String {
    // Handle malformed JSON descriptions and other edge cases
    let mut sanitized = desc.trim().to_string();

    // If the description appears to be truncated or malformed (common signs)
    if sanitized.ends_with(',') || sanitized.ends_with('\\') {
        sanitized = format!(
            "{} [description may be truncated]",
            sanitized.trim_end_matches(',').trim_end_matches('\\')
        );
    }

    // Ensure the description doesn't break out of triple quotes
    // by replacing any potential problematic sequences
    sanitized = sanitized.replace("\"\"\"", "\\\"\\\"\\\"");

    sanitized
}

#[doc(hidden)]
pub mod templates {
    use std::collections::{BTreeMap, HashSet};
    use std::fmt::Write;

    use indexmap::IndexMap;

    /// A tree node representing a Python namespace.
    ///
    /// Types are always rendered at the module top-level (no nesting) to
    /// avoid Python class-scope resolution issues.  The namespace hierarchy
    /// is then rendered as a separate set of namespace `class` wrappers
    /// that contain type aliases pointing to the top-level definitions.
    /// This allows dotted access like `reflectapi_demo.tests.serde.Offer`
    /// while keeping all type definitions in the module globals where
    /// Pydantic can resolve forward-reference annotation strings.
    /// Entry in a Module's type list: the rendered code plus metadata
    /// needed for namespace alias generation.
    pub struct ModuleType {
        /// The rendered Python source code for this type.
        pub rendered: String,
        /// Original fully-qualified Rust type name (e.g.
        /// `myapi::order::OrderInsertData`). Used by the alias
        /// generator to expose the type under both its
        /// flat-prefix-stripped form (`InsertData`) and its Rust-leaf
        /// form (`OrderInsertData`); field annotations elsewhere use
        /// the Rust leaf, so both names must be live in the namespace.
        pub rust_path: String,
    }

    pub struct Module {
        pub name: String,
        pub types: Vec<ModuleType>,
        pub submodules: IndexMap<String, Module>,
    }

    impl Module {
        pub fn is_empty(&self) -> bool {
            self.types.is_empty() && self.submodules.values().all(|m| m.is_empty())
        }

        fn has_namespaces(&self) -> bool {
            !self.submodules.is_empty()
        }

        /// Render this module tree as Python source code.
        ///
        /// Produces two sections:
        /// 1. All type definitions at module top-level (flat)
        /// 2. Namespace class hierarchy with aliases for dotted access
        pub fn render(&self) -> String {
            let mut out = String::new();

            // Part 1: Emit all types at the top level (flat).
            self.collect_types_flat(&mut out);

            // Part 2: Emit namespace class hierarchy with aliases.
            if self.has_namespaces() {
                writeln!(out).unwrap();
                writeln!(out, "# Namespace classes for dotted access to types").unwrap();
                self.render_namespace_aliases(&mut out, 0);
            }

            out
        }

        /// Recursively collect all type definitions from the tree and emit
        /// them at the top level (no indentation wrapping).
        fn collect_types_flat(&self, out: &mut String) {
            for mt in &self.types {
                out.push_str(&mt.rendered);
                out.push('\n');
            }
            for sub in self.submodules.values() {
                sub.collect_types_flat(out);
            }
        }

        /// Extract class and type-alias names defined in rendered type code.
        ///
        /// Looks for patterns like `class FooBar(` or `FooBarVariants = `
        /// at the start of lines.
        fn extract_defined_names(type_code: &str) -> Vec<String> {
            let mut names = Vec::new();
            for line in type_code.lines() {
                // Only match top-level definitions (no leading whitespace)
                // to avoid leaking enum members or nested assignments
                if line.starts_with(' ') || line.starts_with('\t') {
                    continue;
                }
                let trimmed = line.trim();
                if let Some(name) = super::pep695_alias_name(trimmed) {
                    names.push(name.to_string());
                } else if let Some(rest) = trimmed.strip_prefix("class ") {
                    if let Some(paren) = rest.find('(') {
                        let name = &rest[..paren];
                        if !name.is_empty() {
                            names.push(name.to_string());
                        }
                    } else if let Some(colon) = rest.find(':') {
                        let name = &rest[..colon];
                        if !name.is_empty() {
                            names.push(name.to_string());
                        }
                    }
                } else if let Some(eq_pos) = trimmed.find(" = ") {
                    let name = &trimmed[..eq_pos];
                    let value = trimmed[eq_pos + 3..].trim();
                    // Only match PascalCase type aliases (not enum members, constants,
                    // or internal *Variants union aliases).
                    // Skip short names (1-2 chars) which are likely TypeVars, and
                    // also skip any assignment whose value contains `TypeVar`.
                    if name.chars().next().is_some_and(|c| c.is_ascii_uppercase())
                        && !name.chars().all(|c| c.is_ascii_uppercase() || c == '_')
                        && !name.ends_with("Variants")
                        && name.len() > 2
                        && !value.contains("TypeVar")
                    {
                        names.push(name.to_string());
                    }
                }
            }
            names
        }

        /// Render namespace alias classes for dotted access.
        ///
        /// `ns_path` accumulates the namespace segments for computing the
        /// flat name prefix that needs to be stripped.
        fn render_namespace_aliases(&self, out: &mut String, indent_level: usize) {
            self.render_namespace_aliases_inner(out, indent_level, &[]);
        }

        fn render_namespace_aliases_inner(
            &self,
            out: &mut String,
            indent_level: usize,
            ns_path: &[&str],
        ) {
            for sub in self.submodules.values() {
                if sub.is_empty() {
                    continue;
                }
                let indent = " ".repeat(indent_level * 4);
                let inner_indent = " ".repeat((indent_level + 1) * 4);

                writeln!(out, "{indent}class {}:", sub.name).unwrap();
                writeln!(
                    out,
                    "{inner_indent}\"\"\"Namespace for {} types.\"\"\"",
                    sub.name
                )
                .unwrap();

                // Compute the flat PascalCase prefix for this namespace level.
                // e.g., for path ["reflectapi_demo", "tests", "serde"], prefix = "ReflectapiDemoTestsSerde"
                let mut full_path: Vec<&str> = ns_path.to_vec();
                full_path.push(&sub.name);
                let flat_prefix: String = full_path
                    .iter()
                    .map(|seg| {
                        // PascalCase each segment (same logic as to_pascal_case)
                        seg.replace("::", "_")
                            .split('_')
                            .map(|word| {
                                let mut chars = word.chars();
                                match chars.next() {
                                    None => String::new(),
                                    Some(first) => first.to_uppercase().chain(chars).collect(),
                                }
                            })
                            .collect::<Vec<_>>()
                            .join("")
                    })
                    .collect::<Vec<_>>()
                    .join("");

                // Add aliases for ALL names defined in this module's type code.
                // Strip the flat namespace prefix to produce leaf alias names.
                for mt in &sub.types {
                    for flat_name in Self::extract_defined_names(&mt.rendered) {
                        let leaf = if flat_name.starts_with(&flat_prefix) {
                            &flat_name[flat_prefix.len()..]
                        } else {
                            &flat_name
                        };
                        // Skip empty leaves (shouldn't happen, but be safe)
                        if !leaf.is_empty() {
                            writeln!(out, "{inner_indent}{leaf} = {flat_name}").unwrap();
                        }
                    }
                }

                // Recurse into submodules
                if !sub.submodules.is_empty() {
                    writeln!(out).unwrap();
                    sub.render_namespace_aliases_inner(out, indent_level + 1, &full_path);
                }

                writeln!(out).unwrap();
            }
        }
    }

    pub struct FileHeader {
        pub schema_name: String,
        pub schema_description: String,
    }

    impl FileHeader {
        pub fn render(&self) -> String {
            format!(
                "{}\nfrom __future__ import annotations\n",
                header_docstring(&self.schema_name, &self.schema_description),
            )
        }
    }

    /// Render the shared `"""..."""` docstring used at the top of every
    /// generated Python file. Mirrors the `// ...` block produced by the
    /// Rust and TypeScript generators so a reader sees the same wording
    /// regardless of which language they're looking at.
    pub fn header_docstring(schema_name: &str, schema_description: &str) -> String {
        let safe_name = super::sanitize_for_docstring(schema_name);
        let description_line = if schema_description.is_empty() {
            String::new()
        } else {
            format!("{}\n", super::sanitize_for_docstring(schema_description))
        };
        format!(
            "\"\"\"\n\
             DO NOT MODIFY THIS FILE MANUALLY\n\
             This file was generated by reflectapi-cli\n\
             Guide: {guide}\n\
             \n\
             Schema name: {safe_name}\n\
             {description_line}\
             \"\"\"\n",
            guide = crate::codegen::CLIENTS_GUIDE,
        )
    }

    #[derive(Clone)]
    pub struct Imports {
        pub has_async: bool,
        pub has_sync: bool,
        pub has_testing: bool,
        pub has_enums: bool,
        pub has_warnings: bool,
        pub extra_stdlib_imports: Vec<String>,
        pub extra_runtime_imports: Vec<String>,
        pub has_generics: bool,
        pub has_annotated: bool,
        pub has_literal: bool,
        pub has_discriminated_unions: bool,
        pub has_externally_tagged_enums: bool,
        pub has_tuple_structs: bool,
        pub global_type_vars: Vec<String>,
        /// At least one streaming endpoint is exposed by the client.
        pub has_streaming: bool,
        /// At least one generated class has an omittable field,
        /// so the bundle needs to import
        /// `ReflectapiPartialModel`.
        pub has_partial_models: bool,
        pub has_forward_compatible_enums: bool,
        pub has_typed_flattened_enum: bool,
        pub has_field_validators: bool,
        pub has_model_validators: bool,
        pub has_new_types: bool,
    }

    pub struct DataClass {
        pub name: String,
        pub description: Option<String>,
        pub fields: Vec<Field>,
        pub is_tuple: bool,
        pub is_generic: bool,
        pub generic_params: Vec<String>,
        pub flattened_groups: Vec<FlattenedGroup>,
    }

    /// The fields an optional flattened group contributes to a model. Serde
    /// writes all of the group or none of it.
    #[derive(Clone, Debug, Default, PartialEq)]
    pub struct FlattenedGroup {
        pub fields: Vec<String>,
        /// The fields every present group has.
        pub required: Vec<String>,
    }

    impl DataClass {
        /// True iff any field may be omitted; the containing class needs
        /// `ReflectapiPartialModel` so that
        /// `model_fields_set` drives wire-format presence.
        fn is_partial(&self) -> bool {
            self.fields.iter().any(|f| f.optional || f.is_partial)
        }

        pub fn render(&self) -> String {
            let mut s = String::new();
            let base_class = if self.is_partial() {
                "ReflectapiPartialModel"
            } else {
                "BaseModel"
            };
            if self.is_generic {
                let params = self.generic_params.join(", ");
                writeln!(s, "class {}({base_class}, Generic[{}]):", self.name, params).unwrap();
            } else {
                writeln!(s, "class {}({base_class}):", self.name).unwrap();
            }
            if let Some(desc) = &self.description {
                let desc = super::sanitize_for_docstring(desc);
                if !desc.is_empty() {
                    writeln!(s, "    \"\"\"{desc}\"\"\"").unwrap();
                }
            }
            writeln!(s).unwrap();
            // `validate_assignment=True` for partial models keeps
            // `model_fields_set` in sync when callers do
            // `m.field = value` after construction (so the assignment
            // actually lands on the wire). Plain BaseModel classes
            // don't need it.
            // `protected_namespaces=()` disables Pydantic's prefix
            // check (it defaults to `("model_",)` so any user field
            // starting with `model_` would raise at class-construction
            // time). `is_pydantic_method_name` already renames the
            // exact-match collisions; this kills the warning for the
            // remaining safe-but-prefixed cases.
            // `defer_build=True` lets the generated package finish
            // importing all namespace modules before Pydantic resolves
            // annotations; `_rebuild.py` then performs a strict rebuild.
            let config = if self.is_partial() || self.fields.iter().any(|f| f.reject_null) {
                "ConfigDict(extra=\"ignore\", populate_by_name=True, validate_assignment=True, protected_namespaces=(), defer_build=True)"
            } else {
                "ConfigDict(extra=\"ignore\", populate_by_name=True, protected_namespaces=(), defer_build=True)"
            };
            writeln!(s, "    model_config = {config}").unwrap();
            writeln!(s).unwrap();
            for field in &self.fields {
                write!(s, "    {}: {}", field.name, field.type_annotation).unwrap();

                // Build Field() kwargs: description, alias, default
                let desc = field
                    .description
                    .as_ref()
                    .filter(|d| !d.is_empty() && !d.starts_with("(flattened"))
                    .map(|d| super::python_string_literal(d));
                // Pydantic >= 2.7 warns when a deprecated field is read and
                // marks it deprecated in the JSON schema.
                let deprecated = field.deprecation_note.as_ref().map(|message| {
                    if message.is_empty() {
                        "True".to_string()
                    } else {
                        super::python_string_literal(message)
                    }
                });

                // Pydantic 2.12.0-2.12.2 on Python 3.14 rejects `x: None = None`
                // under postponed annotations: it mistakes the evaluated
                // annotation for the default and reports a name clash.
                let none_annotation = field.type_annotation.trim() == "None"
                    && (field.optional || field.default_value.is_some());
                if desc.is_some()
                    || field.alias.is_some()
                    || deprecated.is_some()
                    || none_annotation
                {
                    // Need Field() with named arguments
                    write!(s, " = Field(").unwrap();
                    let mut args = Vec::new();
                    if let Some(default) = &field.default_value {
                        args.push(format!("default={default}"));
                    } else if field.optional {
                        args.push("default=None".to_string());
                    }
                    if let Some(alias) = &field.alias {
                        args.push(format!("serialization_alias='{alias}'"));
                        args.push(format!("validation_alias='{alias}'"));
                    }
                    if let Some(ref d) = desc {
                        // `d` is already a complete Python string
                        // literal (quotes included) from
                        // `python_string_literal`.
                        args.push(format!("description={d}"));
                    }
                    if let Some(deprecated) = &deprecated {
                        args.push(format!("deprecated={deprecated}"));
                    }
                    write!(s, "{}", args.join(", ")).unwrap();
                    write!(s, ")").unwrap();
                } else if field.optional {
                    write!(s, " = None").unwrap();
                } else if let Some(default) = &field.default_value {
                    write!(s, " = {default}").unwrap();
                }
                writeln!(s).unwrap();
            }
            let required_defaults = self
                .fields
                .iter()
                .filter(|field| !field.optional && field.default_value.is_some())
                .map(|field| super::python_string_literal(&field.name))
                .collect::<Vec<_>>();
            if !required_defaults.is_empty() {
                writeln!(s).unwrap();
                writeln!(s, "    def model_post_init(self, _context: Any) -> None:").unwrap();
                writeln!(
                    s,
                    "        self.__pydantic_fields_set__.update({{{}}})",
                    required_defaults.join(", ")
                )
                .unwrap();
            }
            s.push_str(&render_null_validator(&self.fields, &self.generic_params));
            s.push_str(&render_flattened_group_validator(
                &self.fields,
                &self.flattened_groups,
            ));
            writeln!(s).unwrap();
            s
        }
    }

    /// Keep None as an unvalidated omission default while rejecting an
    /// explicitly supplied null for fields whose wire type cannot contain it.
    fn render_null_validator(fields: &[Field], generic_params: &[String]) -> String {
        let names = fields
            .iter()
            .filter(|field| {
                field.reject_null
                    // An unresolved T may itself be instantiated as Option<U>.
                    && !generic_params.iter().any(|parameter| {
                        field.type_annotation.strip_suffix(" | None") == Some(parameter.as_str())
                    })
            })
            .map(|field| super::python_string_literal(&field.name))
            .collect::<Vec<_>>();
        if names.is_empty() {
            return String::new();
        }
        format!(
            "\n    @field_validator({}, mode='before')\n    @classmethod\n    def _reflectapi_reject_null(cls, value):\n        if value is None:\n            raise ValueError('Field may be omitted but cannot be null')\n        return value\n",
            names.join(", ")
        )
    }

    fn render_flattened_group_validator(fields: &[Field], groups: &[FlattenedGroup]) -> String {
        let has_field = |name: &String| fields.iter().any(|field| &field.name == name);
        let tuple = |names: &[String]| {
            let names = names
                .iter()
                .map(|name| super::python_string_literal(name))
                .collect::<Vec<_>>();
            match names.as_slice() {
                [name] => format!("({name},)"),
                _ => format!("({})", names.join(", ")),
            }
        };
        let groups = groups
            .iter()
            // A single field is already all of its group or none of it.
            .filter(|group| {
                group.fields.len() > 1
                    && !group.required.is_empty()
                    && group.fields.iter().all(has_field)
            })
            .map(|group| {
                format!(
                    "            ({}, {}),\n",
                    tuple(&group.fields),
                    tuple(&group.required)
                )
            })
            .collect::<String>();
        if groups.is_empty() {
            return String::new();
        }
        format!(
            "\n    @model_validator(mode='after')\n    def _reflectapi_flattened_groups(self):\n        for fields, required in (\n{groups}        ):\n            given = self.model_fields_set.intersection(fields)\n            missing = set(required) - self.model_fields_set\n            if given and missing:\n                raise ValueError(f'Optional flattened group with {{sorted(given)}} is missing {{sorted(missing)}}')\n        return self\n"
        )
    }

    pub struct EnumClass {
        pub name: String,
        pub description: Option<String>,
        pub variants: Vec<EnumVariant>,
        /// Member a `#[serde(other)]` response enum decodes unknown strings to.
        pub fallback: Option<String>,
    }

    impl EnumClass {
        pub fn render(&self) -> String {
            let mut s = String::new();
            writeln!(s, "class {}(str, Enum):", self.name).unwrap();
            if let Some(desc) = &self.description {
                let desc = super::sanitize_for_docstring(desc);
                if !desc.is_empty() {
                    writeln!(s, "    \"\"\"{desc}\"\"\"").unwrap();
                }
            }
            writeln!(s).unwrap();
            if self.variants.is_empty() {
                writeln!(s, "    pass").unwrap();
            } else {
                for variant in &self.variants {
                    writeln!(s, "    {} = \"{}\"", variant.name, variant.value).unwrap();
                }
            }
            if let Some(fallback) = &self.fallback {
                // Mirrors serde: an unknown string, or a single-key map whose value
                // is null, selects the fallback; anything else is rejected.
                writeln!(s).unwrap();
                writeln!(s, "    @classmethod").unwrap();
                writeln!(s, "    def _missing_(cls, value):").unwrap();
                writeln!(s, "        if isinstance(value, dict) and len(value) == 1:").unwrap();
                writeln!(s, "            ((value, content),) = value.items()").unwrap();
                writeln!(s, "            if content is not None:").unwrap();
                writeln!(s, "                return None").unwrap();
                writeln!(s, "            if value in cls._value2member_map_:").unwrap();
                writeln!(s, "                return cls._value2member_map_[value]").unwrap();
                writeln!(s, "        if isinstance(value, str):").unwrap();
                writeln!(s, "            return cls.{fallback}").unwrap();
                writeln!(s, "        return None").unwrap();
            }
            writeln!(s).unwrap();
            s
        }
    }

    pub struct PrimitiveEnumClass {
        pub name: String,
        pub description: Option<String>,
        pub variants: Vec<PrimitiveEnumVariant>,
        pub is_int_enum: bool,
    }

    impl PrimitiveEnumClass {
        pub fn render(&self) -> String {
            let mut s = String::new();
            if self.is_int_enum {
                writeln!(s, "from enum import IntEnum").unwrap();
            } else {
                writeln!(s, "from enum import Enum").unwrap();
            }
            writeln!(s).unwrap();
            let base = if self.is_int_enum { "IntEnum" } else { "Enum" };
            writeln!(s, "class {}({}):", self.name, base).unwrap();
            if let Some(desc) = &self.description {
                let desc = super::sanitize_for_docstring(desc);
                writeln!(s, "    \"\"\"{desc}\"\"\"").unwrap();
                writeln!(s).unwrap();
            }
            for variant in &self.variants {
                writeln!(s).unwrap();
                writeln!(s, "    {} = {}", variant.name, variant.value).unwrap();
                if let Some(desc) = &variant.description {
                    let desc = super::sanitize_for_docstring(desc);
                    writeln!(s, "    \"\"\"{desc}\"\"\"").unwrap();
                }
                writeln!(s).unwrap();
            }
            writeln!(s).unwrap();
            s
        }
    }

    pub struct UnionClass {
        pub name: String,
        pub description: Option<String>,
        pub variants: Vec<UnionVariant>,
        pub discriminator_field: String,
        pub is_generic: bool,
        pub generic_params: Vec<String>,
    }

    impl UnionClass {
        pub fn render(&self) -> String {
            let mut s = String::new();
            if self.is_generic {
                let params = self.generic_params.join(", ");
                writeln!(s).unwrap();
                writeln!(s, "class {}(Generic[{}]):", self.name, params).unwrap();
                let desc = super::sanitize_for_docstring(
                    self.description
                        .as_deref()
                        .unwrap_or("Generated discriminated union type."),
                );
                writeln!(s, "    \"\"\"{desc}\"\"\"").unwrap();
                writeln!(s).unwrap();
                writeln!(s, "    @classmethod").unwrap();
                writeln!(s, "    def __class_getitem__(cls, params):").unwrap();
                writeln!(
                    s,
                    "        \"\"\"Enable subscripting for generic discriminated union.\"\"\""
                )
                .unwrap();
                writeln!(s, "        if not isinstance(params, tuple):").unwrap();
                writeln!(s, "            params = (params,)").unwrap();
                writeln!(
                    s,
                    "        if len(params) != {}:",
                    self.generic_params.len()
                )
                .unwrap();
                writeln!(
                    s,
                    "            raise TypeError(f\"Expected {} type parameters, got {{len(params)}}\")",
                    self.generic_params.len()
                )
                .unwrap();
                writeln!(s).unwrap();
                // Build the Union expression
                let variant_exprs: Vec<String> = self
                    .variants
                    .iter()
                    .map(|v| {
                        let param_exprs: Vec<String> = (0..self.generic_params.len())
                            .map(|i| format!("params[{i}]"))
                            .collect();
                        format!("{}[{}]", v.base_name, param_exprs.join(", "))
                    })
                    .collect();
                writeln!(s, "        return Annotated[").unwrap();
                writeln!(s, "            Union[{}],", variant_exprs.join(", ")).unwrap();
                writeln!(
                    s,
                    "            Field(discriminator='{}')",
                    self.discriminator_field
                )
                .unwrap();
                writeln!(s, "        ]").unwrap();
            } else {
                writeln!(s).unwrap();
                writeln!(s, "class {}(RootModel):", self.name).unwrap();
                let type_annotations: Vec<&str> = self
                    .variants
                    .iter()
                    .map(|v| v.type_annotation.as_str())
                    .collect();
                writeln!(
                    s,
                    "    root: Annotated[Union[{}], Field(discriminator='{}')]",
                    type_annotations.join(", "),
                    self.discriminator_field
                )
                .unwrap();
            }
            writeln!(s).unwrap();
            if !self.is_generic {
                if let Some(desc) = &self.description {
                    let desc = super::sanitize_for_docstring(desc);
                    if !desc.is_empty() {
                        writeln!(s, "\"\"\"{desc}\"\"\"").unwrap();
                    }
                }
            }
            writeln!(s).unwrap();
            s
        }
    }

    pub struct UntaggedUnionClass {
        pub name: String,
        pub description: Option<String>,
        pub variants: Vec<UnionVariant>,
        pub generic_params: Vec<String>,
    }

    impl UntaggedUnionClass {
        pub fn render(&self) -> String {
            let mut s = String::new();
            let type_annotations: Vec<&str> = self
                .variants
                .iter()
                .map(|v| v.type_annotation.as_str())
                .collect();
            if self.generic_params.is_empty() {
                writeln!(s, "{} = Union[{}]", self.name, type_annotations.join(", ")).unwrap();
            } else {
                // A plain `Union[...]` alias cannot be subscripted (`Alias[int]`)
                // because Pydantic returns `Model[T]` as `Model` itself.
                writeln!(
                    s,
                    "type {}[{}] = Union[{}]",
                    self.name,
                    self.generic_params.join(", "),
                    type_annotations.join(", ")
                )
                .unwrap();
            }
            if let Some(desc) = &self.description {
                let desc = super::sanitize_for_docstring(desc);
                if !desc.is_empty() {
                    writeln!(s, "\"\"\"{desc}\"\"\"").unwrap();
                }
            }
            writeln!(s).unwrap();
            s
        }
    }

    pub struct ClientClass {
        pub class_name: String,
        pub async_class_name: String,
        /// The client's own methods and groups.
        pub root: FunctionGroup,
        pub generate_async: bool,
        pub generate_sync: bool,
        pub base_url: Option<String>,
    }

    impl ClientClass {
        pub fn render(&self) -> String {
            let mut s = String::new();
            if self.generate_async {
                self.write_client(&mut s, true);
            }
            writeln!(s).unwrap();
            if self.generate_sync {
                self.write_client(&mut s, false);
            }
            writeln!(s).unwrap();
            s
        }

        fn write_client(&self, s: &mut String, is_async: bool) {
            let (prefix, client_class, base_class, kind) = if is_async {
                ("Async", &self.async_class_name, "AsyncClientBase", "Async")
            } else {
                ("", &self.class_name, "ClientBase", "Synchronous")
            };
            for group in self.root.subgroups.values() {
                Self::write_group(s, group, is_async, client_class);
            }

            writeln!(s).unwrap();
            writeln!(s, "class {client_class}({base_class}):").unwrap();
            writeln!(s, "    \"\"\"{kind} client for the API.\"\"\"").unwrap();
            writeln!(s).unwrap();
            writeln!(s, "    def __init__(").unwrap();
            writeln!(s, "        self,").unwrap();
            if let Some(base_url) = &self.base_url {
                writeln!(s, "        base_url: str = \"{base_url}\",").unwrap();
            } else {
                writeln!(s, "        base_url: str,").unwrap();
            }
            writeln!(s, "        **kwargs: Any,").unwrap();
            writeln!(s, "    ) -> None:").unwrap();
            writeln!(s, "        super().__init__(base_url, **kwargs)").unwrap();
            writeln!(s).unwrap();
            for (name, group) in &self.root.subgroups {
                writeln!(s).unwrap();
                writeln!(
                    s,
                    "        self.{name}: {prefix}{class} = {prefix}{class}(self)",
                    class = group.class_name
                )
                .unwrap();
            }
            writeln!(s).unwrap();

            for function in &self.root.functions {
                Self::write_function(s, function, is_async, false, is_async);
            }
            for alias in &self.root.aliases {
                Self::write_alias(s, alias, "self");
            }
            writeln!(s).unwrap();
        }

        /// Writes `group`'s class after its subgroups'. Every group holds the
        /// client, which its subgroups and aliases reach routes through.
        fn write_group(s: &mut String, group: &FunctionGroup, is_async: bool, client_class: &str) {
            for subgroup in group.subgroups.values() {
                Self::write_group(s, subgroup, is_async, client_class);
            }
            let (prefix, kind) = if is_async {
                ("Async", "Async client")
            } else {
                ("", "Synchronous client")
            };
            let kind = if group.functions.is_empty() && group.subgroups.is_empty() {
                "Deprecated names"
            } else {
                kind
            };

            writeln!(s).unwrap();
            writeln!(s, "class {prefix}{}:", group.class_name).unwrap();
            writeln!(
                s,
                "    \"\"\"{kind} for {} operations.\"\"\"",
                group.path.join(".")
            )
            .unwrap();
            writeln!(s).unwrap();
            writeln!(s, "    def __init__(self, client: {client_class}) -> None:").unwrap();
            writeln!(s, "        self._client = client").unwrap();
            for (name, subgroup) in &group.subgroups {
                writeln!(
                    s,
                    "        self.{name}: {prefix}{class} = {prefix}{class}(client)",
                    class = subgroup.class_name
                )
                .unwrap();
            }

            for function in &group.functions {
                Self::write_function(s, function, is_async, true, true);
            }
            for alias in &group.aliases {
                Self::write_alias(s, alias, "self._client");
            }
            writeln!(s).unwrap();
        }

        /// A property that warns and returns the route's method, so the
        /// deprecated name keeps its signature.
        fn write_alias(s: &mut String, alias: &Alias, client: &str) {
            let warning = super::python_string_literal(&format!(
                "{} is deprecated: use {}",
                alias.old_path, alias.new_path
            ));
            writeln!(s).unwrap();
            writeln!(s, "    @property").unwrap();
            writeln!(
                s,
                "    @typing_extensions.deprecated({warning}, category=None)"
            )
            .unwrap();
            writeln!(s, "    def {}(self):", alias.name).unwrap();
            writeln!(
                s,
                "        warnings.warn({warning}, DeprecationWarning, stacklevel=2)"
            )
            .unwrap();
            writeln!(s, "        return {client}.{}", alias.new_path).unwrap();
        }

        fn write_function(
            s: &mut String,
            function: &Function,
            is_async: bool,
            is_group: bool,
            use_raw_name_for_path_params: bool,
        ) {
            let is_stream = function.stream_item_type.is_some();
            writeln!(s).unwrap();
            let deprecation_warning = function.deprecation_note.as_ref().map(|message| {
                let warn_name = if is_group {
                    function.original_name.as_deref().unwrap_or(&function.name)
                } else {
                    &function.name
                };
                let warning = if message.is_empty() {
                    format!("{warn_name} is deprecated")
                } else {
                    format!("{warn_name} is deprecated: {message}")
                };
                super::python_string_literal(&warning)
            });
            // `category=None`: the decorator is for type checkers (pyright and
            // mypy report call sites); the body below emits the runtime warning.
            if let Some(warning) = &deprecation_warning {
                writeln!(
                    s,
                    "    @typing_extensions.deprecated({warning}, category=None)"
                )
                .unwrap();
            }
            // Method signature. Streaming methods are plain `def` regardless
            // of client kind: the runtime helper *is* the (async) generator,
            // so we just return it.
            if is_async && !is_stream {
                writeln!(s, "    async def {}(", function.name).unwrap();
            } else {
                writeln!(s, "    def {}(", function.name).unwrap();
            }
            writeln!(s, "        self,").unwrap();
            for param in &function.path_params {
                writeln!(s, "        {}: {},", param.name, param.type_annotation).unwrap();
            }
            if function.has_body {
                writeln!(s, "        data: Optional[{}] = None,", function.input_type).unwrap();
            }
            if let Some(headers_type) = &function.headers_type {
                writeln!(s, "        headers: Optional[{headers_type}] = None,").unwrap();
            }
            if let Some(stream_type) = function.api_stream_type(is_async) {
                writeln!(s, "    ) -> {stream_type}:").unwrap();
            } else {
                writeln!(s, "    ) -> {}:", function.api_response_type()).unwrap();
            }

            // Docstring
            let desc = super::sanitize_for_docstring(function.description.as_deref().unwrap_or(""));
            write!(s, "        \"\"\"{desc}").unwrap();
            if function.has_body || !function.path_params.is_empty() {
                writeln!(s).unwrap();
                writeln!(s).unwrap();
                writeln!(s, "        Args:").unwrap();
                if function.has_body {
                    let operation = match function.name.as_str() {
                        "__call__" => function.original_name.as_deref().unwrap_or("__call__"),
                        name => name,
                    };
                    writeln!(
                        s,
                        "            data: Request data for the {operation} operation."
                    )
                    .unwrap();
                }
                for param in &function.path_params {
                    let param_desc = super::sanitize_for_docstring(
                        param.description.as_deref().unwrap_or("Path parameter"),
                    );
                    writeln!(s, "            {}: {}", param.name, param_desc).unwrap();
                }
                writeln!(s).unwrap();
            } else {
                writeln!(s).unwrap();
                writeln!(s).unwrap();
            }
            writeln!(s, "        Returns:").unwrap();
            if let (Some(stream_type), Some(item_type)) = (
                function.api_stream_type(is_async),
                &function.stream_item_type,
            ) {
                writeln!(
                    s,
                    "            {stream_type}: SSE stream of {item_type} items"
                )
                .unwrap();
            } else if let Some(error_type) = &function.error_type {
                writeln!(
                    s,
                    "            {}: Success={}, Error={}",
                    function.api_response_type(),
                    function.output_type,
                    error_type
                )
                .unwrap();
            } else if function.response_headers_type.is_some() {
                writeln!(
                    s,
                    "            {}: Response containing {} data",
                    function.api_response_type(),
                    function.output_type
                )
                .unwrap();
            } else {
                writeln!(
                    s,
                    "            ApiResponse[{}]: Response containing {} data",
                    function.output_type, function.output_type
                )
                .unwrap();
            }
            if let Some(dep_note) = &function.deprecation_note {
                let dep_note = super::sanitize_for_docstring(dep_note);
                writeln!(s).unwrap();
                writeln!(s, "        .. deprecated::").unwrap();
                writeln!(s, "           {dep_note}").unwrap();
            }
            writeln!(s, "        \"\"\"").unwrap();

            // Deprecation warning
            if let Some(warning) = &deprecation_warning {
                writeln!(s).unwrap();
                writeln!(s, "        warnings.warn(").unwrap();
                writeln!(s, "            {warning},").unwrap();
                writeln!(s, "            DeprecationWarning,").unwrap();
                writeln!(s, "            stacklevel=2,").unwrap();
                writeln!(s, "        )").unwrap();
                writeln!(s).unwrap();
            }

            // Path
            writeln!(s, "        path = \"{}\"", function.path).unwrap();

            // Path parameters
            if !function.path_params.is_empty() {
                writeln!(
                    s,
                    "        # Format path parameters using safer string formatting"
                )
                .unwrap();
                writeln!(s, "        path_params = {{").unwrap();
                for param in &function.path_params {
                    let key = if use_raw_name_for_path_params {
                        &param.raw_name
                    } else {
                        &param.name
                    };
                    writeln!(s, "            \"{}\": str({}),", key, param.name).unwrap();
                }
                writeln!(s, "        }}").unwrap();
                writeln!(
                    s,
                    "        for param_name, param_value in path_params.items():"
                )
                .unwrap();
                writeln!(
                    s,
                    "            path = path.replace(\"{{\" + param_name + \"}}\", param_value)"
                )
                .unwrap();
            }
            writeln!(s).unwrap();

            // Request call
            writeln!(s, "        params: dict[str, Any] = {{}}").unwrap();

            let client_prefix = if is_group { "self._client." } else { "self." };
            if is_stream {
                // Streaming: just return the (async) generator from the
                // runtime helper — no await, no async-for indirection.
                writeln!(s, "        return {client_prefix}_make_sse_request(").unwrap();
            } else if is_async {
                writeln!(s, "        return await {client_prefix}_make_request(").unwrap();
            } else {
                writeln!(s, "        return {client_prefix}_make_request(").unwrap();
            }
            // HTTP method intentionally elided — every reflectapi endpoint
            // is POST by design, hardcoded in the runtime.
            writeln!(s, "            path,").unwrap();
            writeln!(s, "            params=params if params else None,").unwrap();
            if function.has_body {
                if function.is_input_primitive {
                    writeln!(s, "            json_data=data,").unwrap();
                } else {
                    writeln!(s, "            json_model=data,").unwrap();
                }
            }
            if function.headers_type.is_some() {
                writeln!(s, "            headers_model=headers,").unwrap();
            }
            if let Some(item_type) = &function.stream_item_type {
                writeln!(s, "            item_model={item_type},").unwrap();
            } else if function.output_type == "Any" {
                writeln!(s, "            response_model=None,").unwrap();
            } else {
                writeln!(s, "            response_model={},", function.output_type).unwrap();
            }
            if let Some(error_type) = &function.error_type {
                writeln!(s, "            error_model={error_type},").unwrap();
            }
            if let Some(response_headers_type) = &function.response_headers_type {
                writeln!(
                    s,
                    "            response_headers_model={response_headers_type},"
                )
                .unwrap();
            }
            writeln!(s, "        )").unwrap();
            writeln!(s).unwrap();
        }
    }

    pub struct TestingModule {
        pub types: Vec<String>,
    }

    impl TestingModule {
        pub fn render(&self) -> String {
            let mut s = String::new();
            writeln!(s, "# Testing utilities").unwrap();
            writeln!(s).unwrap();
            for type_name in &self.types {
                // Convert dotted type ref to a valid Python function name fragment
                let func_suffix = type_name.replace('.', "_").to_lowercase();
                writeln!(s).unwrap();
                writeln!(
                    s,
                    "def create_{func_suffix}_response(value: {type_name}) -> ApiResponse[{type_name}]:",
                )
                .unwrap();
                writeln!(
                    s,
                    "    \"\"\"Create a mock ApiResponse for {type_name}.\"\"\""
                )
                .unwrap();
                writeln!(s, "    return create_api_response(value)").unwrap();
                writeln!(s).unwrap();
            }
            writeln!(s).unwrap();
            writeln!(s, "def create_mock_client() -> MockClient:").unwrap();
            writeln!(s, "    \"\"\"Create a mock client for testing.\"\"\"").unwrap();
            writeln!(s, "    return MockClient()").unwrap();
            s
        }
    }

    #[derive(Clone)]
    pub struct Field {
        pub name: String,
        /// Omission is allowed, but an explicitly supplied null is rejected.
        pub reject_null: bool,
        pub type_annotation: String,
        pub description: Option<String>,
        /// `Deprecation::message()`, `Some("")` if deprecated without a note or dates
        pub deprecation_note: Option<String>,
        pub optional: bool,
        pub default_value: Option<String>,
        pub alias: Option<String>,
        /// This field requires omission-aware serialization in addition to
        /// fields marked optional. Retained for three-state Option metadata.
        pub is_partial: bool,
    }

    pub struct EnumVariant {
        pub name: String,
        pub value: String,
        pub description: Option<String>,
    }

    pub struct PrimitiveEnumVariant {
        pub name: String,
        pub value: String,
        pub description: Option<String>,
    }

    pub struct UnionVariant {
        pub name: String,
        pub type_annotation: String,
        pub base_name: String,
        pub description: Option<String>,
    }

    #[derive(Clone)]
    pub struct Function {
        pub name: String,
        pub original_name: Option<String>,
        pub description: Option<String>,
        pub method: String,
        pub path: String,
        pub input_type: String,
        pub headers_type: Option<String>,
        pub output_type: String,
        pub error_type: Option<String>,
        /// The API's declared response headers model, if any.
        pub response_headers_type: Option<String>,
        pub path_params: Vec<Parameter>,
        pub has_body: bool,
        pub is_input_primitive: bool,
        /// `Deprecation::message()`, `Some("")` if deprecated without a note or dates
        pub deprecation_note: Option<String>,
        /// SSE stream item type name; `None` for non-streaming endpoints.
        pub stream_item_type: Option<String>,
    }

    impl Function {
        /// `ApiResponse[...]` annotation, with only as many type arguments
        /// as needed (the error and headers parameters default to `Any`).
        pub fn api_response_type(&self) -> String {
            match (&self.error_type, &self.response_headers_type) {
                (_, Some(headers)) => format!(
                    "ApiResponse[{}, {}, {headers}]",
                    self.output_type,
                    self.error_type.as_deref().unwrap_or("Any")
                ),
                (Some(error), None) => format!("ApiResponse[{}, {error}]", self.output_type),
                (None, None) => format!("ApiResponse[{}]", self.output_type),
            }
        }

        /// `ApiStream[...]` / `AsyncApiStream[...]` annotation for a streaming
        /// endpoint; `None` if the endpoint doesn't stream.
        pub fn api_stream_type(&self, is_async: bool) -> Option<String> {
            let item_type = self.stream_item_type.as_ref()?;
            let stream = if is_async {
                "AsyncApiStream"
            } else {
                "ApiStream"
            };
            Some(match &self.response_headers_type {
                Some(headers) => format!("{stream}[{item_type}, {headers}]"),
                None => format!("{stream}[{item_type}]"),
            })
        }
    }

    /// The client, or a group of its routes: a class whose attributes are
    /// methods, subgroups and deprecated aliases.
    #[derive(Default)]
    pub struct FunctionGroup {
        /// The attributes from the client to this group; empty for the client.
        pub path: Vec<String>,
        pub class_name: String,
        pub functions: Vec<Function>,
        pub subgroups: BTreeMap<String, FunctionGroup>,
        pub aliases: Vec<Alias>,
    }

    impl FunctionGroup {
        /// The subgroup at `path`, whose parent is this group, made if it's
        /// new.
        pub fn subgroup(&mut self, path: &[String]) -> &mut FunctionGroup {
            let name = path.last().unwrap().clone();
            self.subgroups.entry(name).or_insert_with(|| FunctionGroup {
                path: path.to_vec(),
                ..Default::default()
            })
        }

        /// Whether `name` is an attribute of this group's class.
        pub fn has_member(&self, name: &str) -> bool {
            name == "_client"
                || self.subgroups.contains_key(name)
                || self.functions.iter().any(|f| f.name == name)
                || self.aliases.iter().any(|a| a.name == name)
        }

        /// Makes a route that shares its name with a subgroup the subgroup's
        /// `__call__`, so routes `admin.users` and `admin.users.get` are
        /// `client.admin.users()` and `client.admin.users.get()`.
        pub fn call_routes_named_as_subgroups(&mut self) {
            for mut function in std::mem::take(&mut self.functions) {
                match self.subgroups.get_mut(&function.name) {
                    Some(subgroup) => {
                        function
                            .original_name
                            .get_or_insert_with(|| function.name.clone());
                        function.name = "__call__".to_string();
                        subgroup.functions.push(function);
                    }
                    None => self.functions.push(function),
                }
            }
            for subgroup in self.subgroups.values_mut() {
                subgroup.call_routes_named_as_subgroups();
            }
        }

        pub fn has_aliases(&self) -> bool {
            !self.aliases.is_empty() || self.subgroups.values().any(Self::has_aliases)
        }

        /// Names each subgroup's class after its path, numbering a name whose
        /// sync or async class is `taken`.
        pub fn assign_class_names(&mut self, taken: &mut HashSet<String>) {
            for group in self.subgroups.values_mut() {
                let base = format!("{}Client", super::to_pascal_case(&group.path.join("_")));
                let mut name = base.clone();
                for n in 2.. {
                    if !taken.contains(&name) && !taken.contains(&format!("Async{name}")) {
                        break;
                    }
                    name = format!("{base}{n}");
                }
                taken.insert(format!("Async{name}"));
                taken.insert(name.clone());
                group.class_name = name;
                group.assign_class_names(taken);
            }
        }
    }

    /// A route's name in an earlier grouping, kept as a deprecated alias.
    pub struct Alias {
        pub name: String,
        /// The alias's path from the client, such as `pets_list.all`.
        pub old_path: String,
        /// The route's path from the client, such as `pets.list_all`.
        pub new_path: String,
    }

    #[derive(Clone)]
    pub struct Parameter {
        pub name: String,     // Sanitized Python variable name (snake_case)
        pub raw_name: String, // Original parameter name as it appears in the path
        pub type_annotation: String,
        pub description: Option<String>,
    }

    // Templates for externally tagged enum variants
    pub struct UnitVariantClass {
        pub name: String,
        pub variant_name: String,
        pub description: Option<String>,
    }

    impl UnitVariantClass {
        pub fn render(&self) -> String {
            let mut s = String::new();
            writeln!(s, "class {}(BaseModel):", self.name).unwrap();
            if let Some(desc) = &self.description {
                let desc = super::sanitize_for_docstring(desc);
                if !desc.is_empty() {
                    writeln!(s, "    \"\"\"{desc}\"\"\"").unwrap();
                } else {
                    writeln!(
                        s,
                        "    \"\"\"Unit variant for externally tagged enum.\"\"\""
                    )
                    .unwrap();
                }
            } else {
                writeln!(
                    s,
                    "    \"\"\"Unit variant for externally tagged enum.\"\"\""
                )
                .unwrap();
            }
            writeln!(
                s,
                "    model_config = ConfigDict(extra=\"ignore\", protected_namespaces=(), defer_build=True)"
            )
            .unwrap();
            writeln!(s).unwrap();
            writeln!(s, "    def model_dump(self, **kwargs):").unwrap();
            writeln!(
                s,
                "        \"\"\"Serialize as just the variant name string for unit variants.\"\"\""
            )
            .unwrap();
            writeln!(s, "        return \"{}\"", self.variant_name).unwrap();
            writeln!(s).unwrap();
            writeln!(s, "    def model_dump_json(self, **kwargs):").unwrap();
            writeln!(
                s,
                "        \"\"\"Serialize as JSON string for unit variants.\"\"\""
            )
            .unwrap();
            writeln!(s, "        import json").unwrap();
            writeln!(s, "        return json.dumps(self.model_dump(**kwargs))").unwrap();
            s
        }
    }

    pub struct TupleVariantClass {
        pub name: String,
        pub variant_name: String,
        pub fields: Vec<Field>,
        pub description: Option<String>,
    }

    impl TupleVariantClass {
        pub fn render(&self) -> String {
            let mut s = String::new();
            writeln!(s, "class {}(BaseModel):", self.name).unwrap();
            if let Some(desc) = &self.description {
                let desc = super::sanitize_for_docstring(desc);
                if !desc.is_empty() {
                    writeln!(s, "    \"\"\"{desc}\"\"\"").unwrap();
                } else {
                    writeln!(
                        s,
                        "    \"\"\"Tuple variant for externally tagged enum.\"\"\""
                    )
                    .unwrap();
                }
            } else {
                writeln!(
                    s,
                    "    \"\"\"Tuple variant for externally tagged enum.\"\"\""
                )
                .unwrap();
            }
            writeln!(s).unwrap();
            let assignment = if self.fields.iter().any(|field| field.reject_null) {
                ", validate_assignment=True"
            } else {
                ""
            };
            writeln!(
                s,
                "    model_config = ConfigDict(extra=\"ignore\", protected_namespaces=(), defer_build=True{assignment})"
            )
            .unwrap();
            writeln!(s).unwrap();
            for field in &self.fields {
                write!(s, "    {}: {}", field.name, field.type_annotation).unwrap();
                if let Some(default) = &field.default_value {
                    write!(s, " = {default}").unwrap();
                } else if field.optional {
                    write!(s, " = None").unwrap();
                }
                writeln!(s).unwrap();
            }
            writeln!(s).unwrap();
            s.push_str(&render_null_validator(&self.fields, &[]));
            writeln!(s, "    def model_dump(self, **kwargs):").unwrap();
            writeln!(
                s,
                "        \"\"\"Serialize as externally tagged tuple variant.\"\"\""
            )
            .unwrap();
            let field_refs: Vec<String> = self
                .fields
                .iter()
                .map(|f| format!("self.{}", f.name))
                .collect();
            writeln!(s, "        fields = [{}]", field_refs.join(", ")).unwrap();
            writeln!(s, "        return {{\"{}\": fields}}", self.variant_name).unwrap();
            writeln!(s).unwrap();
            writeln!(s, "    def model_dump_json(self, **kwargs):").unwrap();
            writeln!(
                s,
                "        \"\"\"Serialize as JSON for externally tagged tuple variant.\"\"\""
            )
            .unwrap();
            writeln!(s, "        import json").unwrap();
            writeln!(s, "        return json.dumps(self.model_dump(**kwargs))").unwrap();
            s
        }
    }

    pub struct StructVariantClass {
        pub name: String,
        pub variant_name: String,
        pub fields: Vec<Field>,
        pub description: Option<String>,
    }

    impl StructVariantClass {
        pub fn render(&self) -> String {
            let mut s = String::new();
            writeln!(s, "class {}(BaseModel):", self.name).unwrap();
            if let Some(desc) = &self.description {
                let desc = super::sanitize_for_docstring(desc);
                if !desc.is_empty() {
                    writeln!(s, "    \"\"\"{desc}\"\"\"").unwrap();
                } else {
                    writeln!(
                        s,
                        "    \"\"\"Struct variant for externally tagged enum.\"\"\""
                    )
                    .unwrap();
                }
            } else {
                writeln!(
                    s,
                    "    \"\"\"Struct variant for externally tagged enum.\"\"\""
                )
                .unwrap();
            }
            let assignment = if self.fields.iter().any(|field| field.reject_null) {
                ", validate_assignment=True"
            } else {
                ""
            };
            writeln!(
                s,
                "    model_config = ConfigDict(extra=\"ignore\", protected_namespaces=(), defer_build=True{assignment})"
            )
            .unwrap();
            writeln!(s).unwrap();
            for field in &self.fields {
                write!(s, "    {}: {}", field.name, field.type_annotation).unwrap();
                if let Some(default) = &field.default_value {
                    write!(s, " = {default}").unwrap();
                } else if field.optional {
                    write!(s, " = None").unwrap();
                }
                writeln!(s).unwrap();
            }
            writeln!(s).unwrap();
            s.push_str(&render_null_validator(&self.fields, &[]));
            writeln!(s, "    def model_dump(self, **kwargs):").unwrap();
            writeln!(
                s,
                "        \"\"\"Serialize as externally tagged struct variant.\"\"\""
            )
            .unwrap();
            writeln!(s, "        fields = {{}}").unwrap();
            for field in &self.fields {
                writeln!(
                    s,
                    "        if hasattr(self, '{}') and self.{} is not None:",
                    field.name, field.name
                )
                .unwrap();
                writeln!(
                    s,
                    "            fields['{}'] = self.{}",
                    field.name, field.name
                )
                .unwrap();
            }
            writeln!(s, "        return {{\"{}\": fields}}", self.variant_name).unwrap();
            writeln!(s).unwrap();
            writeln!(s, "    def model_dump_json(self, **kwargs):").unwrap();
            writeln!(
                s,
                "        \"\"\"Serialize as JSON for externally tagged struct variant.\"\"\""
            )
            .unwrap();
            writeln!(s, "        import json").unwrap();
            writeln!(s, "        return json.dumps(self.model_dump(**kwargs))").unwrap();
            s
        }
    }

    pub struct ExternallyTaggedUnionClass {
        pub name: String,
        pub description: Option<String>,
        pub variant_definitions: Vec<String>,
        pub union_variant_names: Vec<String>,
    }

    impl ExternallyTaggedUnionClass {
        pub fn render(&self) -> String {
            let mut s = String::new();
            for variant_def in &self.variant_definitions {
                writeln!(s, "{variant_def}").unwrap();
                writeln!(s).unwrap();
            }
            writeln!(
                s,
                "{} = Union[{}]",
                self.name,
                self.union_variant_names.join(", ")
            )
            .unwrap();
            if let Some(desc) = &self.description {
                let desc = super::sanitize_for_docstring(desc);
                if !desc.is_empty() {
                    writeln!(s, "\"\"\"{desc}\"\"\"").unwrap();
                }
            }
            writeln!(s).unwrap();
            s
        }
    }

    pub struct TupleVariantDataClass {
        pub name: String,
        pub variant_name: String,
        pub field_types: Vec<String>,
        pub field_names: Vec<String>,
        pub description: Option<String>,
    }

    impl TupleVariantDataClass {
        pub fn render(&self) -> String {
            let mut s = String::new();
            writeln!(s, "@dataclass").unwrap();
            writeln!(s, "class {}:", self.name).unwrap();
            if let Some(desc) = &self.description {
                let desc = super::sanitize_for_docstring(desc);
                if !desc.is_empty() {
                    writeln!(s, "    \"\"\"{desc}\"\"\"").unwrap();
                }
            }
            for field_type in &self.field_types {
                writeln!(s, "    {field_type}").unwrap();
            }
            writeln!(s).unwrap();
            writeln!(s, "    def model_dump(self) -> dict:").unwrap();
            writeln!(
                s,
                "        \"\"\"Serialize tuple variant as externally tagged.\"\"\""
            )
            .unwrap();
            let field_refs: Vec<String> = self
                .field_names
                .iter()
                .map(|f| format!("self.{f}"))
                .collect();
            writeln!(s, "        fields = [{}]", field_refs.join(", ")).unwrap();
            writeln!(s, "        return {{\"{}\": fields}}", self.variant_name).unwrap();
            writeln!(s).unwrap();
            writeln!(s, "    def model_dump_json(self, **kwargs) -> str:").unwrap();
            writeln!(s, "        \"\"\"Serialize as JSON.\"\"\"").unwrap();
            writeln!(s, "        import json").unwrap();
            writeln!(s, "        return json.dumps(self.model_dump())").unwrap();
            s
        }
    }

    pub struct StructVariantDataClass {
        pub name: String,
        pub variant_name: String,
        pub field_definitions: Vec<String>,
        pub field_names: Vec<String>,
        pub description: Option<String>,
    }

    impl StructVariantDataClass {
        pub fn render(&self) -> String {
            let mut s = String::new();
            writeln!(s, "@dataclass").unwrap();
            writeln!(s, "class {}:", self.name).unwrap();
            if let Some(desc) = &self.description {
                let desc = super::sanitize_for_docstring(desc);
                if !desc.is_empty() {
                    writeln!(s, "    \"\"\"{desc}\"\"\"").unwrap();
                }
            }
            for field_def in &self.field_definitions {
                writeln!(s, "    {field_def}").unwrap();
            }
            writeln!(s).unwrap();
            writeln!(s, "    def model_dump(self) -> dict:").unwrap();
            writeln!(
                s,
                "        \"\"\"Serialize struct variant as externally tagged.\"\"\""
            )
            .unwrap();
            writeln!(s, "        result = {{}}").unwrap();
            for field_name in &self.field_names {
                writeln!(
                    s,
                    "        if hasattr(self, '{field_name}') and self.{field_name} is not None:"
                )
                .unwrap();
                writeln!(s, "            result['{field_name}'] = self.{field_name}").unwrap();
            }
            writeln!(s, "        return {{\"{}\": result}}", self.variant_name).unwrap();
            writeln!(s).unwrap();
            writeln!(s, "    def model_dump_json(self, **kwargs) -> str:").unwrap();
            writeln!(s, "        \"\"\"Serialize as JSON.\"\"\"").unwrap();
            writeln!(s, "        import json").unwrap();
            writeln!(s, "        return json.dumps(self.model_dump())").unwrap();
            s
        }
    }

    pub struct DiscriminatedUnionEnum {
        pub variant_models: Vec<String>,
        pub union_members: Vec<String>,
        pub union_name: String,
        pub description: Option<String>,
        pub is_generic: bool,
        pub generic_params: Vec<String>,
    }

    impl DiscriminatedUnionEnum {
        pub fn render(&self) -> String {
            let mut s = String::new();
            // TypeVar definitions are emitted once at the top of the file;
            // inline declarations are suppressed to avoid collisions with class names.
            for variant_model in &self.variant_models {
                writeln!(s, "{variant_model}").unwrap();
                writeln!(s).unwrap();
            }
            writeln!(s).unwrap();
            writeln!(s, "# Discriminated union for {}", self.union_name).unwrap();
            writeln!(
                s,
                "{} = Annotated[Union[{}], Field(discriminator='kind')]",
                self.union_name,
                self.union_members.join(", ")
            )
            .unwrap();
            if let Some(desc) = &self.description {
                let desc = super::sanitize_for_docstring(desc);
                writeln!(s, "\"\"\"{desc}\"\"\"").unwrap();
            }
            s
        }
    }

    pub struct ExternallyTaggedEnumCompact {
        pub name: String,
        pub description: Option<String>,
        pub variant_models: Vec<String>,
        pub union_variants: String,
        pub is_single_variant: bool,
        pub variant_entries: Vec<String>,
        pub serializer_entries: Vec<String>,
        /// `(wire_name, shape)` tuples, in union order, for the JSON schema
        pub schema_entries: Vec<String>,
        /// Class names of non-unit variant types (for isinstance checks on direct instances)
        pub variant_class_names: Vec<String>,
        pub is_generic: bool,
        pub generic_params: Vec<String>,
        pub unknown_class_name: Option<String>,
    }

    impl ExternallyTaggedEnumCompact {
        pub fn render(&self) -> String {
            let mut s = String::new();
            for variant_model in &self.variant_models {
                writeln!(s, "{variant_model}").unwrap();
                writeln!(s).unwrap();
            }
            if let Some(name) = &self.unknown_class_name {
                writeln!(s, "class {name}(UnknownEnumValue):").unwrap();
                writeln!(s, "    pass").unwrap();
                writeln!(s).unwrap();
            }
            writeln!(s).unwrap();
            writeln!(s, "# Externally tagged enum using RootModel").unwrap();
            if self.is_single_variant {
                writeln!(s, "{}Variants = {}", self.name, self.union_variants).unwrap();
            } else {
                writeln!(s, "{}Variants = Union[{}]", self.name, self.union_variants).unwrap();
            }
            writeln!(s).unwrap();
            if self.is_generic {
                let params = self.generic_params.join(", ");
                writeln!(
                    s,
                    "class {}(RootModel[{}Variants], Generic[{}]):",
                    self.name, self.name, params
                )
                .unwrap();
            } else {
                writeln!(s, "class {}(RootModel[{}Variants]):", self.name, self.name).unwrap();
            }
            let desc = super::sanitize_for_docstring(
                self.description
                    .as_deref()
                    .unwrap_or("Externally tagged enum"),
            );
            writeln!(s, "    \"\"\"{desc}\"\"\"").unwrap();
            writeln!(s).unwrap();
            if self.is_generic {
                writeln!(s, "    @classmethod").unwrap();
                writeln!(s, "    def __class_getitem__(cls, params):").unwrap();
                writeln!(s, "        return cls").unwrap();
                writeln!(s).unwrap();
            }

            // Emit compact model_validator using helper
            writeln!(s, "    @model_validator(mode='before')").unwrap();
            writeln!(s, "    @classmethod").unwrap();
            writeln!(s, "    def _validate(cls, data):").unwrap();
            write!(s, "        return _parse_externally_tagged(data, {{").unwrap();
            for (i, entry) in self.variant_entries.iter().enumerate() {
                if i > 0 {
                    write!(s, ", ").unwrap();
                }
                write!(s, "{entry}").unwrap();
            }
            // Build the types tuple for isinstance checks on direct variant instances
            let types_tuple = if self.variant_class_names.is_empty() {
                "()".to_string()
            } else if self.variant_class_names.len() == 1 {
                format!("({},)", self.variant_class_names[0])
            } else {
                format!("({})", self.variant_class_names.join(", "))
            };
            let unknown_arg = self
                .unknown_class_name
                .as_ref()
                .map(|name| format!(", unknown_type={name}, strict_unit=True"))
                .unwrap_or_default();
            writeln!(
                s,
                "}}, {types_tuple}, \"{name}\"{unknown_arg})",
                name = self.name
            )
            .unwrap();
            writeln!(s).unwrap();

            // Emit compact model_serializer using helper
            writeln!(s, "    @model_serializer").unwrap();
            writeln!(s, "    def _serialize(self):").unwrap();
            write!(
                s,
                "        return _serialize_externally_tagged(self.root, {{"
            )
            .unwrap();
            for (i, entry) in self.serializer_entries.iter().enumerate() {
                if i > 0 {
                    write!(s, ", ").unwrap();
                }
                write!(s, "{entry}").unwrap();
            }
            writeln!(s, "}}, \"{name}\")", name = self.name).unwrap();
            writeln!(s).unwrap();

            // Pydantic never runs the hooks above to build a JSON schema.
            writeln!(s, "    @classmethod").unwrap();
            writeln!(
                s,
                "    def __get_pydantic_json_schema__(cls, core_schema, handler):"
            )
            .unwrap();
            writeln!(
                s,
                "        return _externally_tagged_json_schema(core_schema, handler, ({},))",
                self.schema_entries.join(", ")
            )
            .unwrap();
            s
        }
    }
}

/// Pydantic equivalent of monomorphization: for any struct that uses
/// `serde(flatten)` over a generic parameter, rewrite every concrete
/// instantiation as its own non-generic struct in the schema. The
/// existing flatten-of-concrete-type rendering then handles them
/// correctly.
///
/// Rust and TypeScript handle this case dynamically (serde flatten at
/// runtime; intersection types at the type level). Pydantic has no
/// equivalent — `Generic[T]` can't be told to lift T's fields into the
/// outer model when T is bound. So we resolve the polymorphism here.
fn monomorphize_flatten_generics(schema: &mut Schema) -> anyhow::Result<()> {
    use reflectapi_schema::{Instantiate as _, Visitor};
    use std::ops::ControlFlow;

    // 1. Mark structs whose fields flatten a generic parameter
    //    (directly, or wrapped in Option<T>).
    fn flattened_target_is_typevar(type_ref: &TypeReference, params: &BTreeSet<&str>) -> bool {
        if params.contains(type_ref.name.as_str()) {
            return true;
        }
        // serde unwraps Option in flatten position, so a flattened
        // `Option<T>` still requires monomorphization.
        if type_ref.name == "std::option::Option" || type_ref.name == "reflectapi::Option" {
            if let Some(inner) = type_ref.type_argument(0) {
                return flattened_target_is_typevar(inner, params);
            }
        }
        false
    }

    let mut marked: BTreeSet<String> = {
        let mut out = BTreeSet::new();
        for ts in [&schema.input_types, &schema.output_types] {
            for typ in ts.types() {
                if let Type::Struct(s) = typ {
                    if s.parameters.is_empty() {
                        continue;
                    }
                    let params: BTreeSet<&str> =
                        s.parameters.iter().map(|p| p.name.as_str()).collect();
                    if s.fields
                        .iter()
                        .any(|f| f.flattened() && flattened_target_is_typevar(&f.type_ref, &params))
                    {
                        out.insert(s.name.clone());
                    }
                }
            }
        }
        out
    };
    if marked.is_empty() {
        return Ok(());
    }

    // Transitive marking: a generic struct G that doesn't itself have
    // flatten-over-typevar must still be monomorphized if any of its
    // fields references a (transitively-)marked struct using G's
    // TypeVars as args. Otherwise, when concrete usages of G are
    // resolved to monomorphized forms, the inner marked-struct ref
    // would be left dangling at G's TypeVar — and removing the
    // original marked struct would leave G's leftover reference
    // pointing at nothing.
    //
    // Iterate to fixed point so chains like A<T> → B<T> → MarkedC<T>
    // all get marked.
    /// True if `tr`'s tree mentions any of the enclosing TypeVars at
    /// any depth. A TypeVar leaf is a zero-arg ref whose name is one
    /// of the enclosing parameters.
    fn ref_tree_contains_typevar(tr: &TypeReference, typevars: &BTreeSet<&str>) -> bool {
        if tr.arguments.is_empty() && typevars.contains(tr.name.as_str()) {
            return true;
        }
        tr.type_arguments()
            .any(|a| ref_tree_contains_typevar(a, typevars))
    }
    fn ref_uses_marked_with_typevar(
        type_ref: &TypeReference,
        marked: &BTreeSet<String>,
        typevars: &BTreeSet<&str>,
    ) -> bool {
        // Marked struct used with at least one arg that mentions an
        // enclosing TypeVar somewhere in its tree (not just the
        // immediate arg). `Marked<Option<I>>`, `Marked<Vec<Box<T>>>`,
        // and `Marked<I>` all qualify — without this, the wrapper
        // doesn't get transitively marked, the inner marked struct
        // gets removed in step 6, and the wrapper's ref dangles.
        if marked.contains(&type_ref.name)
            && type_ref
                .type_arguments()
                .any(|a| ref_tree_contains_typevar(a, typevars))
        {
            return true;
        }
        type_ref
            .type_arguments()
            .any(|a| ref_uses_marked_with_typevar(a, marked, typevars))
    }
    loop {
        let mut new_marks: BTreeSet<String> = BTreeSet::new();
        for ts in [&schema.input_types, &schema.output_types] {
            for typ in ts.types() {
                match typ {
                    Type::Struct(s) => {
                        if s.parameters.is_empty() || marked.contains(&s.name) {
                            continue;
                        }
                        let typevars: BTreeSet<&str> =
                            s.parameters.iter().map(|p| p.name.as_str()).collect();
                        if s.fields
                            .iter()
                            .any(|f| ref_uses_marked_with_typevar(&f.type_ref, &marked, &typevars))
                        {
                            new_marks.insert(s.name.clone());
                        }
                    }
                    Type::Enum(e) => {
                        if e.parameters.is_empty() || marked.contains(&e.name) {
                            continue;
                        }
                        let typevars: BTreeSet<&str> =
                            e.parameters.iter().map(|p| p.name.as_str()).collect();
                        let any = e.variants.iter().any(|v| {
                            v.fields.iter().any(|f| {
                                ref_uses_marked_with_typevar(&f.type_ref, &marked, &typevars)
                            })
                        });
                        if any {
                            new_marks.insert(e.name.clone());
                        }
                    }
                    Type::Primitive(_) => {}
                }
            }
        }
        if new_marks.is_empty() {
            break;
        }
        marked.extend(new_marks);
    }

    // 2. Walk every type reference reachable from functions and types,
    //    rewriting marked refs in place (bottom-up) to their mangled
    //    monomorphized names. Each new (struct, normalized_args) pair
    //    is registered in `concrete`. Nested patterns like
    //    `OuterMarked<InnerMarked<I, D>, C>` resolve correctly because
    //    the inner ref is normalized first, so the outer's key is
    //    `(OuterMarked, [InnerMarked_I_D, C])` — concrete on both
    //    sides.
    let mut concrete: BTreeMap<(String, Vec<TypeArgument>), String> = BTreeMap::new();
    let mut registered: BTreeSet<String> = BTreeSet::new();

    /// A type-ref is "concrete" if it resolves to a real schema type,
    /// to one of our own monomorphized names (which will be inserted
    /// in step 4), or is built up from concrete refs. A bare ref like
    /// `T` with no arguments, no schema entry, and not yet registered
    /// as a mono'd name is a TypeVar from some enclosing generic
    /// context — substituting it now would produce a struct body
    /// that still references a TypeVar.
    fn is_concrete(
        type_ref: &TypeReference,
        schema: &Schema,
        registered: &BTreeSet<String>,
    ) -> bool {
        if type_ref.arguments.is_empty()
            && schema.get_type(&type_ref.name).is_none()
            && !registered.contains(&type_ref.name)
        {
            return false;
        }
        type_ref
            .type_arguments()
            .all(|a| is_concrete(a, schema, registered))
    }

    fn normalize_marked_refs(
        type_ref: &mut TypeReference,
        marked: &BTreeSet<String>,
        concrete: &mut BTreeMap<(String, Vec<TypeArgument>), String>,
        registered: &mut BTreeSet<String>,
        schema: &Schema,
    ) -> anyhow::Result<()> {
        // Bottom-up: arguments first, so this ref's args are already
        // resolved by the time we form the lookup key.
        for a in type_ref
            .arguments
            .iter_mut()
            .filter_map(TypeArgument::as_type_mut)
        {
            normalize_marked_refs(a, marked, concrete, registered, schema)?;
        }
        if !marked.contains(&type_ref.name) || type_ref.arguments.is_empty() {
            return Ok(());
        }
        // If any arg is a TypeVar from an enclosing generic context
        // (e.g. `Inner<T>` inside `struct Outer<T> { ... }`), this
        // ref isn't a concrete instantiation — it's a generic-position
        // use of a marked struct. Don't register: when the enclosing
        // generic resolves to a concrete instantiation, the
        // substituted args will be concrete and we'll register then.
        if !type_ref
            .type_arguments()
            .all(|a| is_concrete(a, schema, registered))
        {
            return Ok(());
        }
        let key = (type_ref.name.clone(), type_ref.arguments.clone());
        let mangled = if let Some(existing) = concrete.get(&key) {
            existing.clone()
        } else {
            let typ = schema
                .input_types
                .get_type(&type_ref.name)
                .or_else(|| schema.output_types.get_type(&type_ref.name))
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "monomorphization: marked type '{}' missing from schema",
                        type_ref.name
                    )
                })?;
            // Register before recursing so cycles can't loop forever
            // (a marked type that transitively contains a ref to itself
            // with the same args would otherwise spin).
            let mangled = mangle_monomorphized_name(&type_ref.name, &type_ref.arguments);
            concrete.insert(key, mangled.clone());
            registered.insert(mangled.clone());

            // Substitute with the (already-normalized) args and recurse
            // into the resulting variants/fields so any further marked
            // refs there get registered too. Both Struct and Enum
            // implement Instantiate.
            match typ {
                Type::Struct(s) => {
                    let s = s.clone();
                    if s.parameters.len() != type_ref.arguments.len() {
                        anyhow::bail!(
                            "monomorphization: arity mismatch for struct '{}': expected {}, got {}",
                            type_ref.name,
                            s.parameters.len(),
                            type_ref.arguments.len(),
                        );
                    }
                    let mono = s.instantiate(&type_ref.arguments);
                    for f in mono.fields.iter() {
                        let mut tr = f.type_ref.clone();
                        normalize_marked_refs(&mut tr, marked, concrete, registered, schema)?;
                    }
                }
                Type::Enum(e) => {
                    let e = e.clone();
                    if e.parameters.len() != type_ref.arguments.len() {
                        anyhow::bail!(
                            "monomorphization: arity mismatch for enum '{}': expected {}, got {}",
                            type_ref.name,
                            e.parameters.len(),
                            type_ref.arguments.len(),
                        );
                    }
                    let mono = e.instantiate(&type_ref.arguments);
                    for v in mono.variants.iter() {
                        for f in v.fields.iter() {
                            let mut tr = f.type_ref.clone();
                            normalize_marked_refs(&mut tr, marked, concrete, registered, schema)?;
                        }
                    }
                }
                Type::Primitive(_) => {
                    anyhow::bail!(
                        "monomorphization: marked '{}' resolved to a primitive — only structs and enums can be monomorphized",
                        type_ref.name,
                    );
                }
            }
            mangled
        };
        type_ref.name = mangled;
        type_ref.arguments.clear();
        Ok(())
    }

    // We mutate clones to drive registration; the schema itself is
    // rewritten in step 5 by the Visitor. Doing it here too would
    // double-edit refs we've already normalized.
    let mut seeds: Vec<TypeReference> = Vec::new();
    for f in &schema.functions {
        if let Some(t) = &f.input_type {
            seeds.push(t.clone());
        }
        if let Some(t) = &f.input_headers {
            seeds.push(t.clone());
        }
        match &f.output_type {
            OutputType::Complete { output_type } => {
                if let Some(t) = output_type {
                    seeds.push(t.clone());
                }
            }
            OutputType::Stream { item_type } => {
                seeds.push(item_type.clone());
            }
        }
        if let Some(t) = &f.error_type {
            seeds.push(t.clone());
        }
        if let Some(t) = &f.response_headers {
            seeds.push(t.clone());
        }
    }
    for ts in [&schema.input_types, &schema.output_types] {
        for typ in ts.types() {
            match typ {
                Type::Struct(s) => {
                    for field in s.fields.iter() {
                        seeds.push(field.type_ref.clone());
                    }
                }
                Type::Enum(e) => {
                    for v in &e.variants {
                        for field in v.fields.iter() {
                            seeds.push(field.type_ref.clone());
                        }
                    }
                }
                Type::Primitive(_) => {}
            }
        }
    }
    for mut seed in seeds {
        normalize_marked_refs(&mut seed, &marked, &mut concrete, &mut registered, schema)?;
    }

    // 4a. Sanity-check the mangling table for collisions before
    //     inserting. If two distinct (struct, args) keys resolved to
    //     the same mangled name, `insert_type` would silently drop
    //     the second insert and one schema's body would survive
    //     under both keys' lookups — exactly the silent-data-loss
    //     class of bug we're trying to prevent.
    {
        let mut seen: BTreeMap<&String, &(String, Vec<TypeArgument>)> = BTreeMap::new();
        for (key, mangled) in concrete.iter() {
            if let Some(prev) = seen.insert(mangled, key) {
                anyhow::bail!(
                    "monomorphization: mangled-name collision: \
                     '{mangled}' generated by both {key:?} and {prev:?}. \
                     This is a codegen bug — please file an issue with \
                     the offending schema.",
                );
            }
        }
    }

    // 4. Insert monomorphized types into both typespaces (mirroring the
    //    location of the original generic). Both struct and enum
    //    instantiations are supported — a generic enum used as a
    //    variant container for marked structs needs its own concrete
    //    monomorphizations or the variant's field references would
    //    dangle after step 6 removes the originals.
    for ((name, args), mangled) in concrete.iter() {
        for ts_is_input in [true, false] {
            let ts = if ts_is_input {
                &schema.input_types
            } else {
                &schema.output_types
            };
            let typ = match ts.get_type(name) {
                Some(t) => t.clone(),
                None => continue,
            };
            let mono = match typ {
                Type::Struct(s) => {
                    let mut mono = s.instantiate(args);
                    mono.name = mangled.clone();
                    Type::Struct(mono)
                }
                Type::Enum(e) => {
                    let mut mono = e.instantiate(args);
                    mono.name = mangled.clone();
                    Type::Enum(mono)
                }
                Type::Primitive(_) => continue,
            };
            let target = if ts_is_input {
                &mut schema.input_types
            } else {
                &mut schema.output_types
            };
            target.insert_type(mono);
        }
    }

    // 5. Rewrite every type reference of the form `Marked<args>` to the
    //    mangled name with no args.
    struct Rewriter<'a> {
        table: &'a BTreeMap<(String, Vec<TypeArgument>), String>,
    }
    impl<'a> Visitor for Rewriter<'a> {
        type Output = ();
        fn visit_type_ref(
            &mut self,
            type_ref: &mut TypeReference,
        ) -> ControlFlow<Self::Output, Self::Output> {
            // Recurse into args first so inner refs resolve before outer
            // lookup. Cleared args after the outer match means leaf-first
            // is fine here too.
            for a in type_ref
                .arguments
                .iter_mut()
                .filter_map(TypeArgument::as_type_mut)
            {
                let _ = self.visit_type_ref(a);
            }
            let key = (type_ref.name.clone(), type_ref.arguments.clone());
            if let Some(mangled) = self.table.get(&key) {
                type_ref.name = mangled.clone();
                type_ref.arguments.clear();
            }
            ControlFlow::Continue(())
        }
    }
    let mut r = Rewriter { table: &concrete };
    let _ = r.visit_schema_inputs(schema);
    let _ = r.visit_schema_outputs(schema);

    // 6. Drop the original generic marked types — they have no live
    //    references after rewriting, and emitting them would produce a
    //    bare `Generic[T]` class with the flatten field missing (the
    //    bug we're fixing). `remove_type` invalidates the typespace's
    //    internal index map, so subsequent lookups rebuild it.
    for name in &marked {
        let _ = schema.input_types.remove_type(name);
        let _ = schema.output_types.remove_type(name);
    }

    // 7. Post-pass invariant check (debug builds). Catches two
    //    failure classes:
    //      - dangling refs to a removed marked type (anywhere)
    //      - TypeVar leak in a body we *just monomorphized* (only
    //        on types we created — original schema bodies can
    //        legitimately reference external names like
    //        chrono::Utc as type-arg phantoms or const-generic
    //        scalars that aren't standalone schema entries)
    //
    //    Run in debug builds only. Errors here mean the pass has
    //    a logic bug; that's a developer-visible problem.
    debug_assert_monomorphization_invariants(schema, &marked, &registered);

    Ok(())
}

#[cfg(debug_assertions)]
// `monomorphized` holds the names of types we just created (the
// values of the `concrete` table). Only those bodies need the
// TypeVar-leak check — everything else was in the schema before
// this pass and isn't our concern here.
fn debug_assert_monomorphization_invariants(
    schema: &Schema,
    marked: &BTreeSet<String>,
    monomorphized: &BTreeSet<String>,
) {
    // Walk every type ref reachable from functions and types.
    fn walk_ref<F: FnMut(&TypeReference)>(tr: &TypeReference, f: &mut F) {
        f(tr);
        for a in tr.type_arguments() {
            walk_ref(a, f);
        }
    }

    let mut violations: Vec<String> = Vec::new();

    // Check 1: no dangling refs to removed marked types, anywhere
    // they could appear. Function-level refs first.
    for fn_def in &schema.functions {
        for site in [
            fn_def.input_type.as_ref(),
            fn_def.input_headers.as_ref(),
            match &fn_def.output_type {
                OutputType::Complete { output_type } => output_type.as_ref(),
                OutputType::Stream { item_type } => Some(item_type),
            },
            fn_def.error_type.as_ref(),
            fn_def.response_headers.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            walk_ref(site, &mut |tr| {
                if marked.contains(&tr.name) {
                    violations.push(format!(
                        "function {:?} still references removed marked type '{}' \
                         (post-pass dangling ref)",
                        fn_def.name, tr.name,
                    ));
                }
            });
        }
    }

    // Then in every type's body. Plus a narrower TypeVar-leak
    // check that only fires inside bodies of types we just
    // monomorphized.
    for ts in [&schema.input_types, &schema.output_types] {
        for typ in ts.types() {
            let (type_name, fields_iter): (&str, Box<dyn Iterator<Item = (&str, &TypeReference)>>) =
                match typ {
                    Type::Struct(s) => (
                        s.name.as_str(),
                        Box::new(s.fields.iter().map(|f| (f.name(), &f.type_ref))),
                    ),
                    Type::Enum(e) => (
                        e.name.as_str(),
                        Box::new(
                            e.variants
                                .iter()
                                .flat_map(|v| v.fields.iter().map(|f| (f.name(), &f.type_ref))),
                        ),
                    ),
                    Type::Primitive(_) => continue,
                };
            let we_monomorphized_this = monomorphized.contains(type_name);
            for (field_name, type_ref) in fields_iter {
                walk_ref(type_ref, &mut |tr| {
                    if marked.contains(&tr.name) {
                        violations.push(format!(
                            "{type_name:?}, field {field_name:?} references removed marked type '{}'",
                            tr.name,
                        ));
                    }
                    if we_monomorphized_this
                        && tr.arguments.is_empty()
                        && schema.get_type(&tr.name).is_none()
                    {
                        violations.push(format!(
                            "{type_name:?}, field {field_name:?} references unknown type '{}' \
                             (TypeVar leak in monomorphized body)",
                            tr.name,
                        ));
                    }
                });
            }
        }
    }
    if !violations.is_empty() {
        panic!(
            "monomorphize_flatten_generics: post-pass invariants violated:\n  {}",
            violations.join("\n  "),
        );
    }
}

#[cfg(not(debug_assertions))]
#[allow(dead_code)]
fn debug_assert_monomorphization_invariants(
    _schema: &Schema,
    _marked: &BTreeSet<String>,
    _monomorphized: &BTreeSet<String>,
) {
}

/// Mangle a `(struct, args)` instantiation into a fresh schema type
/// name. The struct's full namespace-qualified name is preserved so
/// downstream namespace mangling stays sensible; the suffix encodes
/// each argument's *full* path (`::` flattened to `_`) so two args
/// that share a leaf name but live in different modules don't fuse
/// into one mangled name (which would silently lose one type's
/// fields).
///
/// If the resulting suffix is long enough that downstream class-name
/// handling would hash-truncate (and produce a mismatch between the
/// truncated class definition and the un-truncated dotted-path
/// reference), hash the suffix here. Same hash on both sides → all
/// references stay consistent.
fn mangle_monomorphized_name(struct_name: &str, args: &[TypeArgument]) -> String {
    fn arg_suffix(arg: &TypeArgument) -> String {
        match arg {
            TypeArgument::Type(arg) => type_suffix(arg),
            TypeArgument::Const(value) => value.to_string(),
            _ => unimplemented!("a type argument this generator doesn't know: {arg:?}"),
        }
    }
    fn type_suffix(arg: &TypeReference) -> String {
        // Run the arg name through the same destutter the rest of
        // the class-name pipeline uses. Without this, a type like
        // `uuid::Uuid` produces the suffix `uuid_Uuid`, which then
        // PascalCases to `UuidUuid` in the final class name — making
        // `IdentityData<uuid::Uuid, X>` emit
        // `IdentityDataUuidUuidX` instead of `IdentityDataUuidX`.
        let base = if arg.name.contains("::") {
            let parts: Vec<&str> = arg.name.split("::").collect();
            let pascal_parts: Vec<String> = parts.iter().map(|p| to_pascal_case(p)).collect();
            maybe_destutter_pascal_parts(&pascal_parts)
        } else {
            arg.name.replace("::", "_")
        };
        if arg.arguments.is_empty() {
            base
        } else {
            let inner = arg
                .arguments
                .iter()
                .map(arg_suffix)
                .collect::<Vec<_>>()
                .join("_");
            format!("{base}_{inner}")
        }
    }
    let suffix = args.iter().map(arg_suffix).collect::<Vec<_>>().join("_");

    // Length budget: the FLAT PascalCase class name (namespace +
    // struct + suffix, with `_` collapsed) must stay under 80 chars
    // or downstream `finalize_class_name` will hash-truncate, while
    // `type_name_to_python_ref` would still emit the un-truncated
    // form — yielding two inconsistent names. Predict the
    // post-PascalCase length from the struct's original name + the
    // suffix, hash if it would overflow.
    let candidate = format!("{struct_name}_{suffix}");
    let pascal_len = pascal_case_len(&candidate);
    const FLAT_NAME_BUDGET: usize = 80;
    if pascal_len <= FLAT_NAME_BUDGET {
        return candidate;
    }
    // Trim the suffix to fit. We keep as much human-readable prefix as
    // we can; the remaining bytes are a stable 8-hex-char hash.
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    struct_name.hash(&mut h);
    suffix.hash(&mut h);
    let hash = format!("{:08x}", h.finish() & 0xFFFF_FFFF);
    // Pascal-collapsed budget for the suffix:
    let head_pascal = pascal_case_len(&format!("{struct_name}_"));
    let hash_pascal = pascal_case_len(&format!("_{hash}"));
    let suffix_budget = FLAT_NAME_BUDGET.saturating_sub(head_pascal + hash_pascal);
    // Walk the suffix one byte at a time tracking PascalCase length.
    let mut keep = 0usize;
    let mut pascal = 0usize;
    let bytes = suffix.as_bytes();
    while keep < bytes.len() && pascal < suffix_budget {
        if bytes[keep] != b'_' {
            pascal += 1;
        }
        keep += 1;
    }
    let trimmed = std::str::from_utf8(&bytes[..keep]).unwrap_or("");
    format!("{struct_name}_{trimmed}_{hash}")
}

/// Count the chars that a `_`-separated identifier would have once
/// PascalCased (to_pascal_case) — `_` becomes a word boundary that
/// disappears, so the post-Pascal length is the number of non-`_`
/// chars.
fn pascal_case_len(s: &str) -> usize {
    s.bytes().filter(|&b| b != b'_' && b != b':').count()
}

#[cfg(test)]
mod tests {
    use super::{
        build_python_class_name_map, generate_init_py, mangle_monomorphized_name,
        sanitize_for_docstring, Config,
    };
    use crate::TypeReference;

    #[test]
    fn omittable_field_of_a_unit_type_is_none_once() {
        let schema: crate::Schema = serde_json::from_value(serde_json::json!({
            "name": "units",
            "input_types": {"types": [
                {"kind": "primitive", "name": "std::tuple::Tuple0"},
                {"kind": "struct", "name": "Marker", "fields": "none"},
                {"kind": "struct", "name": "Request", "fields": {"named": [
                    {"name": "nothing", "type": {"name": "std::tuple::Tuple0"}},
                    {"name": "marker", "type": {"name": "Marker"}}
                ]}}
            ]}
        }))
        .unwrap();
        let python = super::generate(
            schema,
            &Config {
                format: false,
                ..Config::default()
            },
        )
        .unwrap();
        assert!(
            python.contains("nothing: None = Field(default=None)\n"),
            "{python}"
        );
        assert!(!python.contains("None | None"), "{python}");
    }

    #[test]
    fn optional_nonnullable_fields_reject_explicit_null_without_validating_defaults() {
        let schema: crate::Schema = serde_json::from_value(serde_json::json!({
            "name": "null-contract",
            "input_types": {"types": [
                {"kind": "primitive", "name": "u32"},
                {"kind": "primitive", "name": "std::tuple::Tuple0"},
                {"kind": "primitive", "name": "serde_json::Value"},
                {"kind": "primitive", "name": "std::option::Option", "parameters": [{"name": "T"}]},
                {"kind": "struct", "name": "Request", "fields": {"named": [
                    {"name": "limit", "serde_name": "page-size", "type": {"name": "u32"}},
                    {"name": "optional_nullable", "type": {"name": "std::option::Option", "arguments": [{"name": "u32"}]}},
                    {"name": "required_nullable", "required": true, "type": {"name": "std::option::Option", "arguments": [{"name": "u32"}]}},
                    {"name": "unit", "type": {"name": "std::tuple::Tuple0"}},
                    {"name": "json", "type": {"name": "serde_json::Value"}}
                ]}}
            ]}
        })).unwrap();
        let config = Config {
            format: false,
            ..Config::default()
        };
        let python = super::generate(schema.clone(), &config).unwrap();
        assert!(python.contains("class Request(ReflectapiPartialModel):"));
        assert!(python.contains("@field_validator(\"limit\", mode='before')"));
        assert!(python.contains("def _reflectapi_reject_null(cls, value):"));
        assert!(python.contains("validate_assignment=True"));
        assert!(python.contains("required_nullable: int | None\n"));
        assert!(!python.contains("validate_default=True"));
        let files = super::generate_files(schema, &config).unwrap();
        let module = files
            .values()
            .find(|source| source.contains("class Request("))
            .unwrap();
        assert!(module.contains("field_validator"));
        assert!(module.contains("@field_validator(\"limit\", mode='before')"));
    }

    #[test]
    fn unresolved_generic_default_does_not_reject_nullable_instantiations() {
        let schema: crate::Schema = serde_json::from_value(serde_json::json!({
            "name": "generic-null-contract",
            "input_types": {"types": [
                {"kind": "struct", "name": "Generic", "parameters": [{"name": "T"}],
                 "fields": {"named": [{"name": "value", "type": {"name": "T"}}]}}
            ]}
        }))
        .unwrap();
        let python = super::generate(
            schema,
            &Config {
                format: false,
                ..Config::default()
            },
        )
        .unwrap();
        assert!(!python.contains("@field_validator("));
    }

    #[test]
    fn required_discriminator_defaults_are_marked_present_for_serialization() {
        let model = super::templates::DataClass {
            name: "TaggedVariant".into(),
            description: None,
            fields: vec![super::templates::Field {
                name: "kind".into(),
                reject_null: false,
                type_annotation: "Literal['Variant']".into(),
                description: None,
                deprecation_note: None,
                optional: false,
                default_value: Some("'Variant'".into()),
                alias: None,
                is_partial: false,
            }],
            is_tuple: false,
            is_generic: false,
            generic_params: vec![],
            flattened_groups: Vec::new(),
        };
        let python = model.render();
        assert!(python.contains("def model_post_init(self, _context: Any) -> None:"));
        assert!(python.contains("self.__pydantic_fields_set__.update({\"kind\"})"));
        let (field_name, _) =
            super::sanitize_field_name_with_alias("model_post_init", "model_post_init");
        assert_ne!(field_name, "model_post_init");
    }

    #[test]
    fn nullable_fallback_and_untagged_unit_alias_keep_explicit_null() {
        let schema: crate::Schema = serde_json::from_value(serde_json::json!({
            "name": "nullable-aliases",
            "input_types": {"types": [
                {"kind": "primitive", "name": "u32"},
                {"kind": "primitive", "name": "std::option::Option", "parameters": [{"name": "T"}]},
                {"kind": "primitive", "name": "std::vec::Vec", "parameters": [{"name": "T"}]},
                {"kind": "primitive", "name": "std::sync::Arc", "parameters": [{"name": "T"}], "fallback": {"name": "T"}},
                {"kind": "enum", "name": "Nullable", "representation": "none", "variants": [{"name": "Unit", "fields": "none"}]},
                {"kind": "struct", "name": "Request", "fields": {"named": [
                    {"name": "wrapped", "type": {"name": "std::sync::Arc", "arguments": [{"name": "std::option::Option", "arguments": [{"name": "u32"}]}]}},
                    {"name": "alias", "type": {"name": "Nullable"}},
                    {"name": "items", "type": {"name": "std::vec::Vec", "arguments": [{"name": "std::option::Option", "arguments": [{"name": "u32"}]}]}}
                ]}}
            ]}
        })).unwrap();
        let python = super::generate(
            schema,
            &Config {
                format: false,
                ..Config::default()
            },
        )
        .unwrap();
        assert!(python.contains("@field_validator(\"items\", mode='before')"));
        assert!(!python.contains("@field_validator(\"wrapped\""));
        assert!(!python.contains("@field_validator(\"alias\""));
    }

    #[test]
    fn docstring_sanitizer_escapes_quotes_that_touch_delimiters() {
        let doc = "ends in a \"quote\"";
        let sanitized = sanitize_for_docstring(doc);
        let rendered = format!("\"\"\"{sanitized}\"\"\"");

        assert_eq!(sanitized, "ends in a \\\"quote\\\"");
        assert_eq!(rendered, "\"\"\"ends in a \\\"quote\\\"\"\"\"");
        assert!(!rendered.contains("\"quote\"\"\"\""));
    }

    #[test]
    fn python_init_exports_client() {
        let init_py = generate_init_py(&Config::default());
        assert!(init_py.contains("from ._client import AsyncClient, Client"));
        assert!(init_py.contains("__all__ = [\"AsyncClient\", \"Client\"]"));
        assert!(!init_py.contains("SyncClient"));
    }

    /// The generated `_client.py` for routes with these names.
    fn client_for_routes(names: &[&str]) -> String {
        let mut schema = crate::Schema::new();
        schema.functions = names
            .iter()
            .map(|&name| {
                let mut function = reflectapi_schema::Function::new(name.to_string());
                function.path = "/api".into();
                function
            })
            .collect();
        let config = Config {
            format: false,
            ..Config::default()
        };
        let mut files = super::generate_files(schema, &config).unwrap();
        let client = files.remove("_client.py").unwrap();
        for name in names {
            assert!(client.contains(&format!("path = \"/api/{name}\"")));
        }
        assert!(!client.contains("def ("));
        client
    }

    /// The bodies of the async and sync classes named `class`.
    fn class_bodies<'a>(client: &'a str, class: &str) -> [&'a str; 2] {
        ["Async", ""].map(|prefix| {
            client
                .split_once(&format!("\nclass {prefix}{class}"))
                .unwrap_or_else(|| panic!("no class {prefix}{class}"))
                .1
                .split("\nclass ")
                .next()
                .unwrap()
        })
    }

    #[test]
    fn function_grouping_follows_dotted_route_names() {
        let client = client_for_routes(&[
            "enum_",
            "delete_",
            "_private",
            "users_read",
            "orders.get",
            "orders.get_",
            "pets.list_all",
            "offer_rules.get",
            "admin.users.get",
            "admin.users.keys.rotate",
        ]);

        for body in class_bodies(&client, "Client(") {
            for name in ["enum_", "delete_", "_private", "users_read"] {
                assert!(body.contains(&format!("def {name}(\n")), "{name}");
            }
            for group in ["orders", "pets", "offer_rules", "admin"] {
                assert!(body.contains(&format!("self.{group}: ")), "{group}");
            }
        }
        for body in class_bodies(&client, "OrdersClient:") {
            assert!(body.contains("def get(\n"));
            assert!(body.contains("def get_(\n"));
        }
        for body in class_bodies(&client, "PetsClient:") {
            assert!(body.contains("def list_all(\n"));
        }
        for body in class_bodies(&client, "OfferRulesClient:") {
            assert!(body.contains("def get(\n"));
        }
        let [async_admin, admin] = class_bodies(&client, "AdminClient:");
        assert!(async_admin
            .contains("self.users: AsyncAdminUsersClient = AsyncAdminUsersClient(client)"));
        assert!(admin.contains("self.users: AdminUsersClient = AdminUsersClient(client)"));
        let [async_users, users] = class_bodies(&client, "AdminUsersClient:");
        assert!(async_users
            .contains("self.keys: AsyncAdminUsersKeysClient = AsyncAdminUsersKeysClient(client)"));
        assert!(users.contains("self.keys: AdminUsersKeysClient = AdminUsersKeysClient(client)"));
        for body in [async_users, users] {
            assert!(body.contains("def get(\n"));
        }
        for body in class_bodies(&client, "AdminUsersKeysClient:") {
            assert!(body.contains("def rotate(\n"));
        }
    }

    #[test]
    fn function_grouping_calls_a_route_named_as_a_group() {
        let client = client_for_routes(&["pets", "pets.list", "admin.users", "admin.users.get"]);

        for body in class_bodies(&client, "Client(") {
            assert!(body.contains("self.pets: "));
            assert!(!body.contains("def pets("));
        }
        for body in class_bodies(&client, "PetsClient:") {
            assert!(body.contains("def __call__(\n"));
            assert!(body.contains("def list(\n"));
        }
        for body in class_bodies(&client, "AdminClient:") {
            assert!(body.contains("self.users: "));
            assert!(!body.contains("def users("));
        }
        let [async_users, users] = class_bodies(&client, "AdminUsersClient:");
        assert!(async_users.contains("async def __call__(\n"));
        assert!(users.contains("    def __call__(\n"));
        for body in [async_users, users] {
            assert!(body.contains("def get(\n"));
        }
    }

    #[test]
    fn function_group_classes_avoid_model_names() {
        use reflectapi_schema::{Field, Fields, Struct, Type, TypeReference};

        let mut schema = crate::Schema::new();
        let mut model = Struct::new("AdminUsersClient");
        model.fields = Fields::Named(vec![Field::new(
            "id".into(),
            TypeReference::new("u32", vec![]),
        )]);
        schema.input_types.insert_type(Type::Struct(model));
        let mut function = reflectapi_schema::Function::new("admin.users.get".into());
        function.path = "/api".into();
        function.input_type = Some(TypeReference::new("AdminUsersClient", vec![]));
        schema.functions.push(function);
        let config = Config {
            format: false,
            ..Config::default()
        };

        let code = super::generate(schema, &config).unwrap();
        assert_eq!(code.matches("\nclass AdminUsersClient(").count(), 1);
        assert!(code.contains("\nclass AdminUsersClient2:"));
        assert!(code.contains("\nclass AsyncAdminUsersClient2:"));
        assert!(code.contains("self.users: AdminUsersClient2 = AdminUsersClient2(client)"));
    }

    #[test]
    fn function_grouping_keeps_legacy_paths_as_deprecated_aliases() {
        let client = client_for_routes(&[
            "enum_",
            "orders.get_",
            "users_read",
            "pets.list_all",
            "offer_rules.get",
            "admin.users.get",
            "admin.users_get",
            "admin.roles.list",
            "jobs",
            "jobs_run",
        ]);
        let alias = |name: &str, old: &str, new: &str| {
            let warning = format!("\"{old} is deprecated: use {new}\"");
            format!(
                "    @property\n    @typing_extensions.deprecated({warning}, category=None)\n    \
                 def {name}(self):\n        \
                 warnings.warn({warning}, DeprecationWarning, stacklevel=2)\n        \
                 return self._client.{new}\n"
            )
        };

        assert!(client.contains("import warnings"));
        // A path that hasn't changed has no alias, nor does `jobs.run`, whose
        // group `jobs` is now a method.
        for old in ["enum_", "orders.get_", "offer_rules.get", "jobs.run"] {
            assert!(!client.contains(&format!("\"{old} is deprecated")), "{old}");
        }
        // A legacy group no new name takes holds just its aliases.
        for (class, old, new) in [
            ("UsersClient:", "users.read", "users_read"),
            ("PetsListClient:", "pets_list.all", "pets.list_all"),
            ("OfferClient:", "offer.rules_get", "offer_rules.get"),
            // `AdminUsersClient` is the class of `admin.users`.
            ("AdminUsersClient2:", "admin_users.get", "admin.users_get"),
        ] {
            let name = old.rsplit('.').next().unwrap();
            for body in class_bodies(&client, class) {
                assert!(body.contains("\"\"\"Deprecated names for "), "{old}");
                assert!(body.contains(&alias(name, old, new)), "{old}");
            }
        }
        // A legacy group that is a new group too gains the aliases no new
        // name takes: `admin.users_get` is a route, not an alias.
        for body in class_bodies(&client, "AdminClient:") {
            assert!(body.contains(&alias("roles_list", "admin.roles_list", "admin.roles.list")));
            assert!(body.contains("def users_get(\n"));
            assert!(!body.contains("def users_get(self):"));
        }
        // The method `jobs` takes the name of `jobs_run`'s legacy group.
        for body in class_bodies(&client, "Client(") {
            assert!(body.contains("def jobs(\n"));
            assert!(body.contains("def jobs_run(\n"));
            assert!(!body.contains("self.jobs:"));
        }
    }

    #[test]
    fn destutter_falls_back_on_collision() {
        let class_names = build_python_class_name_map([
            "OfferRequestPartIdentity",
            "offer_request::OfferRequestPartIdentity",
            "system::SystemVersionInfo",
        ]);

        assert_eq!(
            class_names.get("OfferRequestPartIdentity").unwrap(),
            "OfferRequestPartIdentity"
        );
        assert_eq!(
            class_names
                .get("offer_request::OfferRequestPartIdentity")
                .unwrap(),
            "OfferRequestOfferRequestPartIdentity"
        );
        assert_eq!(
            class_names.get("system::SystemVersionInfo").unwrap(),
            "SystemVersionInfo"
        );
    }

    fn tref(name: &str) -> TypeReference {
        TypeReference::new(name, vec![])
    }

    fn tref_args(name: &str, args: Vec<TypeReference>) -> TypeReference {
        TypeReference::new(name, args.into_iter().map(Into::into).collect())
    }

    #[test]
    fn mangler_distinguishes_namespaces_with_same_leaf() {
        // The pre-fix mangler used only the leaf, so a::Sample and
        // b::Sample collided and one struct's fields were silently
        // dropped (cf. test_generic_flatten_leaf_collision).
        let m1 = mangle_monomorphized_name("Wrap", &[tref("a::Sample").into()]);
        let m2 = mangle_monomorphized_name("Wrap", &[tref("b::Sample").into()]);
        assert_ne!(
            m1, m2,
            "same-leaf args from distinct namespaces must mangle distinctly"
        );
    }

    #[test]
    fn mangler_distinguishes_arity_and_order() {
        let foo_bar = mangle_monomorphized_name("Wrap", &[tref("Foo").into(), tref("Bar").into()]);
        let bar_foo = mangle_monomorphized_name("Wrap", &[tref("Bar").into(), tref("Foo").into()]);
        let foo_only = mangle_monomorphized_name("Wrap", &[tref("Foo").into()]);
        assert_ne!(foo_bar, bar_foo, "arg order must affect mangling");
        assert_ne!(foo_bar, foo_only, "arity must affect mangling");
    }

    #[test]
    fn mangler_distinguishes_nested_args() {
        // Foo<Vec<Bar>> vs Foo<Bar> — the latter is a single concrete
        // arg, the former wraps. The mangler must not collapse them.
        let plain = mangle_monomorphized_name("Wrap", &[tref("Bar").into()]);
        let nested = mangle_monomorphized_name(
            "Wrap",
            &[tref_args("std::vec::Vec", vec![tref("Bar")]).into()],
        );
        assert_ne!(plain, nested);
    }

    #[test]
    fn mangler_long_input_stays_under_class_name_budget() {
        // Realistic deep-nesting case. The post-PascalCase length
        // must not exceed 80 — otherwise downstream
        // `finalize_class_name` would hash-truncate while
        // `type_name_to_python_ref` would emit the un-truncated form
        // and the two refs would disagree.
        let deep = mangle_monomorphized_name(
            "very::long::module::path::OuterWrapper",
            &[
                tref_args(
                    "another::very::long::module::path::InnerWrapper",
                    vec![tref("nested::module::ConcreteTypeName")],
                )
                .into(),
                tref("yet::another::module::path::SecondArg").into(),
            ],
        );
        let pascal_len = super::pascal_case_len(&deep);
        assert!(
            pascal_len <= 80,
            "post-Pascal mangled name '{deep}' exceeds 80 chars (got {pascal_len})",
        );
    }

    /// Regression: the post-pass invariant check used to flag
    /// chrono::Utc as a "TypeVar leak" because it appears as an arg
    /// of chrono::DateTime<Tz> but isn't a standalone schema type.
    /// Const-generic scalars (`[T; 2]`'s 2) had the same issue.
    /// Both are external/structural names that legitimately don't
    /// have schema entries — the check should only fire on bodies
    /// of types we actually monomorphized.
    #[test]
    fn invariant_check_ignores_phantom_type_args_in_unmodified_bodies() {
        // Marked struct + a struct holding a chrono::DateTime<Utc>
        // field. After monomorphization, the marked struct goes
        // away and the holder remains, with its DateTime<Utc> field
        // intact. `chrono::Utc` is registered nowhere — the
        // earlier validator would panic; the narrowed one must not.
        let schema_json = r#"{
            "name": "test",
            "functions": [{
                "name": "f", "path": "",
                "input_type": { "name": "Holder" },
                "output_kind": "complete",
                "output_type": { "name": "Wrapper", "arguments": [{ "name": "Holder" }] },
                "serialization": ["json"]
            }],
            "input_types": { "types": [
                { "kind": "primitive", "name": "chrono::DateTime", "description": "ts",
                  "parameters": [{ "name": "Tz" }],
                  "fallback": { "name": "std::string::String" } },
                { "kind": "primitive", "name": "std::string::String", "description": "s" },
                { "kind": "struct", "name": "Holder",
                  "fields": { "named": [
                    { "name": "ts",
                      "type": { "name": "chrono::DateTime",
                                "arguments": [{ "name": "chrono::Utc" }] },
                      "required": true }
                  ] } },
                { "kind": "struct", "name": "Wrapper",
                  "parameters": [{ "name": "T" }],
                  "fields": { "named": [
                    { "name": "inner", "type": { "name": "T" }, "required": true, "flattened": true }
                  ] } }
            ] },
            "output_types": { "types": [
                { "kind": "primitive", "name": "chrono::DateTime", "description": "ts",
                  "parameters": [{ "name": "Tz" }],
                  "fallback": { "name": "std::string::String" } },
                { "kind": "primitive", "name": "std::string::String", "description": "s" },
                { "kind": "struct", "name": "Holder",
                  "fields": { "named": [
                    { "name": "ts",
                      "type": { "name": "chrono::DateTime",
                                "arguments": [{ "name": "chrono::Utc" }] },
                      "required": true }
                  ] } },
                { "kind": "struct", "name": "Wrapper",
                  "parameters": [{ "name": "T" }],
                  "fields": { "named": [
                    { "name": "inner", "type": { "name": "T" }, "required": true, "flattened": true }
                  ] } }
            ] }
        }"#;
        let schema: crate::Schema = serde_json::from_str(schema_json).unwrap();
        // No panic: the validator must not flag chrono::Utc.
        let py = super::generate(schema, &Config::default()).expect("codegen must run cleanly");
        // Sanity: the chrono mapping made it to the output.
        assert!(py.contains("datetime") || py.contains("Holder"));
    }

    /// End-to-end: a marked struct that flattens its generic param
    /// AND references itself recursively (`Vec<Self<T>>`). The
    /// reflectapi Rust derive macros can't construct such a type
    /// (they overflow during schema building), but a hand-built or
    /// JSON-loaded schema can — and the codegen must terminate
    /// thanks to the register-before-recurse guard in
    /// `normalize_marked_refs`. Without that guard, the second
    /// recursive lookup would re-register and spin.
    #[test]
    fn recursive_marked_struct_terminates_and_renders() {
        let schema_json = r#"{
            "name": "test",
            "functions": [{
                "name": "f",
                "path": "",
                "input_type": { "name": "FlatTree", "arguments": [{ "name": "Item" }] },
                "output_kind": "complete",
                "output_type": { "name": "FlatTree", "arguments": [{ "name": "Item" }] },
                "serialization": ["json"]
            }],
            "input_types": { "types": [
                { "kind": "primitive", "name": "std::string::String", "description": "UTF-8" },
                { "kind": "primitive", "name": "u32", "description": "u32" },
                { "kind": "primitive", "name": "std::vec::Vec", "description": "Vec",
                  "parameters": [{ "name": "T" }] },
                { "kind": "struct", "name": "Item",
                  "fields": { "named": [
                    { "name": "id", "type": { "name": "u32" }, "required": true },
                    { "name": "label", "type": { "name": "std::string::String" }, "required": true }
                  ] } },
                { "kind": "struct", "name": "FlatTree",
                  "parameters": [{ "name": "T" }],
                  "fields": { "named": [
                    { "name": "value", "type": { "name": "T" }, "required": true, "flattened": true },
                    { "name": "children",
                      "type": { "name": "std::vec::Vec",
                                "arguments": [{ "name": "FlatTree", "arguments": [{ "name": "T" }] }] },
                      "required": true }
                  ] } }
            ] },
            "output_types": { "types": [
                { "kind": "primitive", "name": "std::string::String", "description": "UTF-8" },
                { "kind": "primitive", "name": "u32", "description": "u32" },
                { "kind": "primitive", "name": "std::vec::Vec", "description": "Vec",
                  "parameters": [{ "name": "T" }] },
                { "kind": "struct", "name": "Item",
                  "fields": { "named": [
                    { "name": "id", "type": { "name": "u32" }, "required": true },
                    { "name": "label", "type": { "name": "std::string::String" }, "required": true }
                  ] } },
                { "kind": "struct", "name": "FlatTree",
                  "parameters": [{ "name": "T" }],
                  "fields": { "named": [
                    { "name": "value", "type": { "name": "T" }, "required": true, "flattened": true },
                    { "name": "children",
                      "type": { "name": "std::vec::Vec",
                                "arguments": [{ "name": "FlatTree", "arguments": [{ "name": "T" }] }] },
                      "required": true }
                  ] } }
            ] }
        }"#;
        let schema: crate::Schema = serde_json::from_str(schema_json).unwrap();
        let py = super::generate(schema, &Config::default()).expect("codegen must terminate");
        // The monomorphized class is named with both struct path and
        // arg leaf (no namespace prefix on either here, both are
        // top-level). The flatten pulled Item's id+label up; the
        // recursive children list refers back to the same class.
        assert!(py.contains("class FlatTreeItem"));
        assert!(py.contains("children: list[FlatTreeItem]"));
        assert!(py.contains("    id: int"));
        assert!(py.contains("    label: str"));
    }

    /// `Outer { o: u32, #[serde(flatten)] inner: <inner> }` plus `types`.
    fn generate_flattening(
        inner: serde_json::Value,
        types: Vec<serde_json::Value>,
    ) -> anyhow::Result<String> {
        let mut types = types;
        types.push(serde_json::json!({"kind": "primitive", "name": "u32"}));
        types.push(
            serde_json::json!({"kind": "struct", "name": "Outer", "fields": {"named": [
                {"name": "o", "type": {"name": "u32"}, "required": true},
                {"name": "inner", "type": inner, "required": true, "flattened": true}
            ]}}),
        );
        let schema: crate::Schema = serde_json::from_value(serde_json::json!({
            "name": "flattening",
            "input_types": {"types": types}
        }))?;
        super::generate(
            schema,
            &Config {
                format: false,
                ..Config::default()
            },
        )
    }

    /// A flattened newtype or transparent struct around an enum renders as
    /// the enum does when flattened directly: serde writes it the same way.
    #[test]
    fn flattening_a_wrapper_of_an_enum_renders_the_enum() {
        let event = serde_json::json!({"kind": "enum", "name": "Event",
        "representation": {"internal": {"tag": "type"}},
        "variants": [{"name": "Created", "fields": {"named": [
            {"name": "id", "type": {"name": "u32"}, "required": true}
        ]}}]});
        let newtype = serde_json::json!({"kind": "struct", "name": "Newtype",
            "fields": {"unnamed": [{"name": "0", "type": {"name": "Event"}, "required": true}]}});
        let transparent = serde_json::json!({"kind": "struct", "name": "Transparent",
            "transparent": true,
            "fields": {"named": [{"name": "event", "type": {"name": "Event"}, "required": true}]}});
        let outer = |py: &str| {
            let start = py.find("class Outer").unwrap();
            let end = py[start..]
                .find("\n\n\n")
                .map_or(py.len(), |end| start + end);
            py[start..end].to_owned()
        };
        let direct = outer(
            &generate_flattening(serde_json::json!({"name": "Event"}), vec![event.clone()])
                .unwrap(),
        );
        assert!(direct.contains("class OuterCreated"), "{direct}");
        for wrapper in [newtype, transparent] {
            let name = wrapper["name"].as_str().unwrap().to_owned();
            let py = generate_flattening(
                serde_json::json!({"name": name}),
                vec![event.clone(), wrapper],
            )
            .unwrap();
            assert_eq!(outer(&py), direct, "{name}");
        }
    }

    #[test]
    fn flattening_stops_after_ten_nested_levels() {
        let mut types = Vec::new();
        for level in 0..12 {
            let mut fields = vec![serde_json::json!(
                {"name": format!("f{level}"), "type": {"name": "u32"}, "required": true}
            )];
            if level < 11 {
                fields.push(
                    serde_json::json!({"name": "next", "required": true, "flattened": true,
                    "type": {"name": format!("L{}", level + 1)}}),
                );
            }
            types.push(serde_json::json!(
                {"kind": "struct", "name": format!("L{level}"), "fields": {"named": fields}}
            ));
        }
        let py = generate_flattening(serde_json::json!({"name": "L0"}), types).unwrap();
        let outer = &py[py.find("class Outer(").unwrap()..];
        let outer = &outer[..outer.find("\nclass ").unwrap_or(outer.len())];
        for level in 0..=10 {
            assert!(outer.contains(&format!("    f{level}: int\n")), "f{level}");
        }
        assert!(outer.contains(
            "    # Max flattening depth reached for type L11: Any = Field(default=None, description=\"Maximum flattening depth exceeded\")\n"
        ));
        assert!(!outer.contains("f11"));
    }

    #[test]
    fn a_flattened_unit_contributes_no_fields() {
        let py = generate_flattening(
            serde_json::json!({"name": "std::tuple::Tuple0"}),
            vec![serde_json::json!({"kind": "primitive", "name": "std::tuple::Tuple0"})],
        )
        .unwrap();
        let outer = &py[py.find("class Outer(").unwrap()..];
        let outer = &outer[..outer.find("\nclass ").unwrap_or(outer.len())];
        assert!(outer.contains("    o: int\n"));
        assert!(!outer.contains("inner"));
    }

    /// `Outer<T>` flattens `Inner<T>`: `Inner`'s field of its own parameter
    /// `U` is a `T` in `Outer`.
    #[test]
    fn a_flattened_generic_type_has_its_arguments_filled_in() {
        let schema: crate::Schema = serde_json::from_value(serde_json::json!({
            "name": "g",
            "functions": [{"name": "f", "path": "", "input_type": {"name": "Outer", "arguments": [{"name": "u32"}]}, "output_kind": "complete", "serialization": ["json"]}],
            "input_types": {"types": [
                {"kind": "primitive", "name": "u32"},
                {"kind": "struct", "name": "Outer", "parameters": [{"name": "T"}], "fields": {"named": [
                    {"name": "o", "type": {"name": "u32"}, "required": true},
                    {"name": "inner", "type": {"name": "Inner", "arguments": [{"name": "T"}]}, "required": true, "flattened": true}
                ]}},
                {"kind": "struct", "name": "Inner", "parameters": [{"name": "U"}], "fields": {"named": [
                    {"name": "x", "type": {"name": "U"}, "required": true}
                ]}}
            ]}
        })).unwrap();
        let py = super::generate(
            schema,
            &Config {
                format: false,
                ..Config::default()
            },
        )
        .unwrap();
        let outer = &py[py.find("class Outer").unwrap()..];
        let outer = &outer[..outer.find("\nclass ").unwrap_or(outer.len())];
        assert!(outer.contains("    x: T\n"), "{outer}");
    }

    /// Serde writes a `Box<T>` as the `T` it holds, flattened or not.
    #[test]
    fn a_flattened_box_contributes_the_keys_it_holds() {
        let py = generate_flattening(
            serde_json::json!({"name": "std::boxed::Box", "arguments": [{"name": "Inner"}]}),
            vec![
                serde_json::json!({"kind": "primitive", "name": "std::boxed::Box",
                    "parameters": [{"name": "T"}], "fallback": {"name": "T"}}),
                serde_json::json!({"kind": "struct", "name": "Inner",
                    "fields": {"named": [{"name": "a", "type": {"name": "u32"}, "required": true}]}}),
            ],
        )
        .unwrap();
        let outer = &py[py.find("class Outer(").unwrap()..];
        let outer = &outer[..outer.find("\nclass ").unwrap_or(outer.len())];
        assert!(outer.contains("    a: int\n"), "{outer}");
    }

    #[test]
    fn flattening_a_primitive_is_an_error() {
        let err = generate_flattening(serde_json::json!({"name": "u32"}), Vec::new()).unwrap_err();
        assert!(
            format!("{err:#}").contains("cannot flatten primitive type 'u32'"),
            "{err:#}"
        );
    }

    #[test]
    fn flattening_an_unresolved_type_is_an_error() {
        let err =
            generate_flattening(serde_json::json!({"name": "Missing"}), Vec::new()).unwrap_err();
        assert!(format!("{err:#}").contains("Missing"), "{err:#}");
    }

    /// Serde writes the keys of the type a `#[serde(transparent)]` struct wraps.
    #[test]
    fn a_flattened_transparent_struct_contributes_the_keys_it_wraps() {
        let py = generate_flattening(
            serde_json::json!({"name": "Wrapper"}),
            vec![
                serde_json::json!({"kind": "struct", "name": "Wrapper", "transparent": true,
                    "fields": {"named": [{"name": "inner", "type": {"name": "Inner"}, "required": true}]}}),
                serde_json::json!({"kind": "struct", "name": "Inner",
                    "fields": {"named": [{"name": "a", "type": {"name": "u32"}, "required": true}]}}),
            ],
        )
        .unwrap();
        let outer = &py[py.find("class Outer(").unwrap()..];
        let outer = &outer[..outer.find("\nclass ").unwrap_or(outer.len())];
        assert!(outer.contains("    o: int\n    a: int\n"), "{outer}");
        assert!(!outer.contains("inner"), "{outer}");
    }

    /// The schema can't say which keys a tuple struct contributes.
    #[test]
    fn flattening_a_tuple_struct_is_an_error() {
        let err = generate_flattening(
            serde_json::json!({"name": "Tuple"}),
            vec![serde_json::json!({"kind": "struct", "name": "Tuple",
            "fields": {"unnamed": [
                {"name": "0", "type": {"name": "u32"}, "required": true},
                {"name": "1", "type": {"name": "u32"}, "required": true}
            ]}})],
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("cannot flatten 'Tuple' into a model"),
            "{err:#}"
        );
    }

    #[test]
    fn an_internally_tagged_tuple_variant_is_an_error() {
        let schema: crate::Schema = serde_json::from_value(serde_json::json!({
            "name": "internal-tuple",
            "input_types": {"types": [
                {"kind": "primitive", "name": "u32"},
                {"kind": "enum", "name": "E", "representation": {"internal": {"tag": "type"}},
                 "variants": [{"name": "Pair", "fields": {"unnamed": [
                    {"name": "0", "type": {"name": "u32"}},
                    {"name": "1", "type": {"name": "u32"}}
                 ]}}]}
            ]}
        }))
        .unwrap();
        let err = super::generate(
            schema,
            &Config {
                format: false,
                ..Config::default()
            },
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains(
                "Internally tagged tuple variants must contain exactly one type, found 2 in variant Pair"
            ),
            "{err:#}"
        );
    }
}
