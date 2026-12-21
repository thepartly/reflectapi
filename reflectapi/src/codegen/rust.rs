//! Rust client generation: [`generate`] writes one source file, whose client
//! calls the API through [`crate::rt`].

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    ops::ControlFlow,
    process::Command,
};

use anyhow::Context;
use indexmap::IndexMap;
use reflectapi_schema::{Function, OutputType, TypeReference, Visitor};

use super::format_with;

/// Options for [`generate`]. The default neither formats nor typechecks the
/// output.
#[derive(Debug)]
pub struct Config {
    /// Attempt to format the generated code. Will give up if no formatter is found.
    format: bool,
    /// Include tracing in the generated code.
    instrument: bool,
    /// Typecheck the generated code. Will ignore if the typechecker is not available.
    typecheck: bool,
    shared_modules: BTreeSet<String>,
    /// Only include handlers with these tags (empty means include all).
    include_tags: BTreeSet<String>,
    /// Exclude handlers with these tags (empty means exclude none).
    exclude_tags: BTreeSet<String>,
    /// Derives to add to all types.
    base_derives: BTreeSet<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            format: false,
            instrument: false,
            typecheck: false,
            shared_modules: Default::default(),
            include_tags: Default::default(),
            exclude_tags: Default::default(),
            base_derives: BTreeSet::from_iter(["Debug".into()]),
        }
    }
}

impl Config {
    /// Whether to format the output, when a formatter is installed.
    pub fn format(&mut self, format: bool) -> &mut Self {
        self.format = format;
        self
    }

    /// Whether the client instruments its calls with `tracing`.
    pub fn instrument(&mut self, instrument: bool) -> &mut Self {
        self.instrument = instrument;
        self
    }

    /// Whether to typecheck the output, when a typechecker is installed.
    pub fn typecheck(&mut self, typecheck: bool) -> &mut Self {
        self.typecheck = typecheck;
        self
    }

    /// Module paths whose types the client uses from their own crates instead of generating them, as `--shared-modules` does.
    pub fn shared_modules(&mut self, shared_modules: BTreeSet<String>) -> &mut Self {
        self.shared_modules = shared_modules;
        self
    }

    /// Routes to include by tag. Not applied yet: only [`super::openapi`] filters by tags.
    pub fn include_tags(&mut self, include_tags: BTreeSet<String>) -> &mut Self {
        self.include_tags = include_tags;
        self
    }

    /// Routes to leave out by tag. Not applied yet: only [`super::openapi`] filters by tags.
    pub fn exclude_tags(&mut self, exclude_tags: BTreeSet<String>) -> &mut Self {
        self.exclude_tags = exclude_tags;
        self
    }

    /// Derives added to every generated type; `Debug` by default.
    pub fn base_derives(&mut self, base_derives: BTreeSet<String>) -> &mut Self {
        self.base_derives = base_derives;
        self
    }
}

fn discover_error_types(schema: &crate::Schema) -> HashSet<String> {
    // Recursively find all error types returned by functions (and all their nested types) and mark
    // them as error types so that they get the appropriate `Display` and `Error` trait
    // implementations.

    let mut error_types = HashSet::new();
    for function in schema.functions() {
        if let Some(error_type) = function.error_type.as_ref() {
            error_types.insert(error_type.name.clone());
        }
    }

    error_types
}

fn types_referenced_by(
    schema: &mut crate::Schema,
    type_names: &HashSet<String>,
) -> HashSet<String> {
    struct V<'a> {
        out: HashSet<String>,
        schema: &'a mut crate::Schema,
    }

    impl Visitor for V<'_> {
        type Output = ();

        fn visit_top_level_name(
            &mut self,
            name: &mut String,
        ) -> ControlFlow<Self::Output, Self::Output> {
            if !self.out.contains(name) {
                self.out.insert(name.clone());
                if let Some(ty) = self.schema.get_type_mut(name) {
                    // A bit hacky, ideally we'd have a non-mut version of the visitor trait.
                    let mut ty = ty.clone();
                    let _ = self.visit_type(&mut ty);
                }
            }

            ControlFlow::Continue(())
        }
    }

    let mut v = V {
        out: HashSet::new(),
        schema,
    };

    for type_name in type_names {
        let _ = v.visit_type_ref(&mut TypeReference::new(type_name.clone(), vec![]));
    }

    v.out
}

/// Generates the Rust client: the contents of one source file.
pub fn generate(mut schema: crate::Schema, config: &Config) -> anyhow::Result<String> {
    super::validate_response_enums(&schema)?;
    schema.strip_hidden_fields();
    let relaxed_fields = super::schema::relax_deprecated_response_fields(&mut schema);
    let mut implemented_types = __build_implemented_types();
    for type_def in schema
        .input_types()
        .types()
        .chain(schema.output_types().types())
    {
        if config
            .shared_modules
            .iter()
            .any(|m| type_def.name().starts_with(m))
        {
            implemented_types.insert(
                type_def.name().into(),
                format!(
                    "{}{}",
                    type_def.name(),
                    __type_params_to_ts_name(type_def.parameters())
                ),
            );
        }
    }

    let mut rendered_types = HashMap::new();
    let original_type_names = schema.consolidate_types();
    let error_types = discover_error_types(&schema);
    // Types referenced by error types also need `derive(Serialize)` for their generated `Display` implementation.
    let extra_serializable_types = types_referenced_by(&mut schema, &error_types);

    for original_type_name in original_type_names {
        if config
            .shared_modules
            .iter()
            .any(|m| original_type_name.starts_with(m))
        {
            continue;
        }
        if original_type_name.starts_with("std::") || super::is_reflectapi_type(&original_type_name)
        {
            continue;
        }
        let type_def = schema.get_type(&original_type_name).context(format!(
            "internal error: failed to get consolidated type definition for type: {original_type_name}"
        ))?;
        if implemented_types.contains_key(&original_type_name) {
            continue;
        }
        if type_def.as_primitive().is_some() {
            continue;
        }
        rendered_types.insert(
            original_type_name.clone(),
            __render_type(
                config,
                type_def,
                &schema,
                &implemented_types,
                schema.is_input_type(&original_type_name)
                    || extra_serializable_types.contains(&original_type_name),
                schema.is_output_type(&original_type_name),
                error_types.contains(&original_type_name),
                &relaxed_fields,
            )?,
        );
    }

    let functions_by_name = schema
        .functions()
        .map(|f| (f.name.clone(), f))
        .collect::<IndexMap<_, _>>();
    let function_groups = __function_groups_from_function_names(
        schema
            .functions()
            .map(|f| f.name.clone())
            .collect::<Vec<_>>(),
    );

    let mut generated_code = vec![];

    let file_template = templates::__FileHeader {
        name: schema.name.clone(),
        description: schema.description.clone(),
    };
    generated_code.push(file_template.render());

    let module = __interface_types_from_function_group(
        "".into(),
        &function_groups,
        &schema,
        &implemented_types,
        &functions_by_name,
        config,
    );
    let module = templates::__Module {
        name: "interface".into(),
        types: module,
        submodules: IndexMap::new(),
    };
    generated_code.push(module.render());

    let module = __modules_from_rendered_types(schema.consolidate_types(), rendered_types);
    generated_code.push(module.render().trim().to_string());

    let mut generated_code = generated_code.join("\n");

    if config.format {
        generated_code = format_with(
            [Command::new("rustfmt").args(["--edition", "2021"])],
            generated_code,
        )?;
    }

    if config.typecheck {
        typecheck(&generated_code)?;
    }

    Ok(generated_code)
}

fn typecheck(src: &str) -> anyhow::Result<()> {
    super::ensure_typecheck_can_run()?;

    // To avoid pulling and compiling expensive dependencies, there are stubs with the relevant type definitions.
    // These are compiled into `rlib` files are used as dependencies for the typechecking process.

    // Make sure the `Makefile` is also kept in sync
    const SOURCES: &[(&str, &str)] = &[
        (
            "serde_derive.rs",
            include_str!("rust-dependency-stubs/serde_derive.rs"),
        ),
        (
            "serde_json.rs",
            include_str!("rust-dependency-stubs/serde_json.rs"),
        ),
        ("serde.rs", include_str!("rust-dependency-stubs/serde.rs")),
        ("bytes.rs", include_str!("rust-dependency-stubs/bytes.rs")),
        ("http.rs", include_str!("rust-dependency-stubs/http.rs")),
        ("chrono.rs", include_str!("rust-dependency-stubs/chrono.rs")),
        (
            "chrono_tz.rs",
            include_str!("rust-dependency-stubs/chrono_tz.rs"),
        ),
        (
            "reflectapi.rs",
            include_str!("rust-dependency-stubs/reflectapi.rs"),
        ),
        ("url.rs", include_str!("rust-dependency-stubs/url.rs")),
        (
            "futures_util.rs",
            include_str!("rust-dependency-stubs/futures_util.rs"),
        ),
        (
            "rt.rs",
            include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/rt.rs")),
        ),
        (
            "maybe_send.rs",
            include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/maybe_send.rs")),
        ),
        (
            "indexmap.rs",
            include_str!("rust-dependency-stubs/indexmap.rs"),
        ),
        ("Makefile", include_str!("rust-dependency-stubs/Makefile")),
    ];

    let path = super::tmp_path(src);
    std::fs::create_dir_all(&path)?;

    for (name, content) in SOURCES {
        std::fs::write(path.join(name), content)?;
    }

    // The lightweight serde stub gives every type blanket Serialize/Deserialize
    // implementations. It cannot also accept the real custom implementations
    // used by open enums. Cargo integration tests compile those implementations
    // against serde; this pass still checks the surrounding generated client.
    let mut typecheck_src = String::with_capacity(src.len());
    let mut in_open_impl = false;
    for line in src.lines() {
        match line.trim() {
            "// reflectapi-open-impl-start" => in_open_impl = true,
            "// reflectapi-open-impl-end" => in_open_impl = false,
            _ if !in_open_impl => typecheck_src.push_str(line),
            _ => {}
        }
        typecheck_src.push('\n');
    }
    anyhow::ensure!(!in_open_impl, "unterminated open enum implementation");
    std::fs::write(path.join("generated.rs"), typecheck_src)?;

    let output = Command::new("make")
        .current_dir(&path)
        .arg("check")
        .output()?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("rustc typecheck failed (see {}):\n{stderr}", path.display());
    }

    std::fs::remove_dir_all(&path)?;

    Ok(())
}

mod templates {
    use std::collections::BTreeSet;
    use std::fmt::Write;

    use indexmap::IndexMap;

    pub(super) struct __FileHeader {
        pub name: String,
        pub description: String,
    }

    impl __FileHeader {
        pub fn render(&self) -> String {
            let description_line = if self.description.is_empty() {
                String::new()
            } else {
                format!("// {}\n", self.description)
            };
            let guide = crate::codegen::CLIENTS_GUIDE;
            format!(
                "// DO NOT MODIFY THIS FILE MANUALLY\n\
                 // This file was generated by reflectapi-cli\n\
                 // Guide: {guide}\n\
                 //\n\
                 // Schema name: {}\n\
                 {}\
                 \n\
                 #![allow(non_camel_case_types)]\n\
                 #![allow(dead_code)]\n\
                 // The file may be included as a module of a crate that has\n\
                 // no `reqwest` feature, and that does not name every item\n\
                 // `reflectapi::rt` re-exports.\n\
                 #![allow(unexpected_cfgs)]\n\
                 #![allow(unused_imports)]\n\
                 \n\
                 pub use reflectapi::rt::*;\n\
                 pub use interface::Interface;",
                self.name, description_line
            )
        }
    }

    pub(super) struct __Module {
        pub name: String,
        pub types: Vec<String>,
        pub submodules: IndexMap<String, __Module>,
    }

    impl __Module {
        fn submodules_sorted(&self) -> Vec<&__Module> {
            let mut submodules = self.submodules.values().collect::<Vec<_>>();
            submodules.sort_by(|a, b| a.name.cmp(&b.name));
            submodules
        }

        fn is_empty(&self) -> bool {
            self.types.is_empty() && self.submodules.iter().all(|(_, m)| m.is_empty())
        }

        pub fn render(&self) -> String {
            let mut out = String::new();
            if !self.name.is_empty() && !self.is_empty() {
                write!(out, "\npub mod {} {{", self.name).unwrap();
            }
            for t in &self.types {
                write!(out, "\n{t}").unwrap();
            }
            for module in self.submodules_sorted() {
                out.push_str(&module.render());
            }
            if !self.name.is_empty() && !self.is_empty() {
                write!(out, "\n\n}}").unwrap();
            }
            out
        }
    }

    pub(super) struct __Struct {
        pub name: String,
        pub description: String,
        pub fields: Vec<__Field>,
        pub is_tuple: bool,
        pub is_input_type: bool,
        pub is_output_type: bool,
        pub is_error_type: bool,
        pub base_derives: BTreeSet<String>,
        pub codegen_config: reflectapi_schema::RustTypeCodegenConfig,
    }

    impl __Struct {
        fn render_brackets(&self) -> (&'static str, &'static str) {
            if self.is_tuple {
                ("(", ");")
            } else {
                ("{", "}")
            }
        }

        fn render_attributes_derive(&self) -> String {
            let mut attrs = self.codegen_config.additional_derives.clone();
            attrs.extend(self.base_derives.iter().cloned());
            if self.is_input_type || self.is_error_type {
                attrs.insert("serde::Serialize".into());
            }
            if self.is_output_type {
                attrs.insert("serde::Deserialize".into());
            }
            if attrs.is_empty() {
                "".into()
            } else {
                format!(
                    "#[derive({})]",
                    attrs.into_iter().collect::<Vec<_>>().join(", ")
                )
            }
        }

        pub fn render(&self) -> String {
            let brackets = self.render_brackets();
            let mut out = format!(
                "\n{}{}\npub struct {} {}",
                self.description,
                self.render_attributes_derive(),
                self.name,
                brackets.0,
            );
            for field in &self.fields {
                write!(out, "\n    {},", field.render()).unwrap();
            }
            write!(out, "\n{}", brackets.1).unwrap();

            if self.is_error_type {
                write!(
                    out,
                    "\n\nimpl std::fmt::Display for {} {{\n\
                         fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {{\n\
                             write!(f, \"{{}}\", reflectapi::rt::error_to_string(self))\n\
                         }}\n\
                     }}\n\n\
                     impl std::error::Error for {} {{}}\n",
                    self.name, self.name,
                )
                .unwrap();
            }
            out.push('\n');
            out
        }
    }

    pub(super) struct __Enum {
        pub name: String,
        pub base_name: String,
        pub parameters: Vec<String>,
        pub description: String,
        pub variants: Vec<__Variant>,
        pub representation: crate::Representation,
        pub open: bool,
        pub is_input_type: bool,
        pub is_output_type: bool,
        pub is_error_type: bool,
        pub codegen_config: reflectapi_schema::RustTypeCodegenConfig,
        pub base_derives: BTreeSet<String>,
    }

    impl __Enum {
        fn derive_name(derive: &str) -> &str {
            derive.rsplit("::").next().unwrap_or(derive)
        }

        fn private_type_name(&self, preferred: &str) -> String {
            let mut name = preferred.to_owned();
            while self.parameters.iter().any(|parameter| parameter == &name) {
                name.push('_');
            }
            name
        }

        fn requests_serialize(&self) -> bool {
            self.codegen_config
                .additional_derives
                .iter()
                .chain(&self.base_derives)
                .any(|derive| Self::derive_name(derive) == "Serialize")
        }

        fn render_attributes_derive(&self) -> String {
            let mut attrs = self.codegen_config.additional_derives.clone();
            attrs.extend(self.base_derives.iter().cloned());
            if self.open {
                // Open enums implement serde themselves so unknown variants retain
                // their original tags and complete JSON values.
                attrs.retain(|derive| {
                    !matches!(Self::derive_name(derive), "Serialize" | "Deserialize")
                });
            } else {
                if self.is_input_type || self.is_error_type {
                    attrs.insert("serde::Serialize".into());
                }
                if self.is_output_type {
                    attrs.insert("serde::Deserialize".into());
                }
            }
            if attrs.is_empty() {
                "".into()
            } else {
                format!(
                    "#[derive({})]",
                    attrs.into_iter().collect::<Vec<_>>().join(", ")
                )
            }
        }

        fn render_attributes(&self) -> String {
            let mut attrs = vec![];
            match &self.representation {
                crate::Representation::External => {}
                crate::Representation::Internal { tag } => {
                    attrs.push(format!("tag = \"{tag}\""));
                }
                crate::Representation::Adjacent { tag, content } => {
                    attrs.push(format!("tag = \"{tag}\""));
                    attrs.push(format!("content = \"{content}\""));
                }
                crate::Representation::None => {
                    attrs.push("untagged".into());
                }
            }
            if attrs.is_empty() {
                "".into()
            } else {
                format!("#[serde({})]\n    ", attrs.join(", "))
            }
        }

        pub fn render(&self) -> anyhow::Result<String> {
            let unknown_name = if self.open {
                let mut name = "Unknown".to_owned();
                while self.variants.iter().any(|variant| variant.name == name) {
                    name.push('_');
                }
                Some(name)
            } else {
                None
            };
            let mut out = format!(
                "\n{}{}\n{}pub enum {} {{",
                self.description,
                self.render_attributes_derive(),
                if self.open {
                    String::new()
                } else {
                    self.render_attributes()
                },
                self.name,
            );
            for variant in &self.variants {
                write!(
                    out,
                    "\n    {}",
                    if self.open {
                        variant.render_plain()?
                    } else {
                        variant.render(true)?
                    }
                )
                .unwrap();
            }
            if let Some(name) = &unknown_name {
                write!(
                    out,
                    "\n    {name} {{ tag: std::string::String, raw: reflectapi::rt::serde_json::Value }},"
                )
                .unwrap();
            }
            out.push_str("\n}\n");

            if let Some(name) = unknown_name {
                out.push_str("\n// reflectapi-open-impl-start\n");
                out.push_str(&self.render_open_deserialize(&name)?);
                if self.is_input_type || self.is_error_type || self.requests_serialize() {
                    out.push_str(&self.render_open_serialize(&name)?);
                }
                out.push_str("\n// reflectapi-open-impl-end\n");
            }

            if self.is_error_type {
                let (impl_prefix, display_type, bounds) = self.render_error_impl_parts();
                write!(
                    out,
                    "\nimpl{impl_prefix} std::fmt::Display for {display_type}{bounds} {{\n\
                         fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {{\n\
                             write!(f, \"{{}}\", reflectapi::rt::error_to_string(self))\n\
                         }}\n\
                     }}\n\n\
                     impl{impl_prefix} std::error::Error for {display_type}{bounds} {{}}\n",
                )
                .unwrap();
            }
            out.push('\n');
            Ok(out)
        }

        fn render_error_impl_parts(&self) -> (String, String, String) {
            let params = self.parameters.join(", ");
            if params.is_empty() {
                return (String::new(), self.base_name.clone(), String::new());
            }
            let bounds = self
                .parameters
                .iter()
                .map(|param| format!("{param}: serde::Serialize + std::fmt::Debug"))
                .collect::<Vec<_>>()
                .join(", ");
            (
                format!("<{params}>"),
                format!("{}<{params}>", self.base_name),
                format!(" where {bounds}"),
            )
        }

        fn render_open_deserialize(&self, unknown_name: &str) -> anyhow::Result<String> {
            let deserializer_type = self.private_type_name("__ReflectapiDeserializer");
            let helper_type = self.private_type_name("__ReflectapiKnown");
            let params = self.parameters.join(", ");
            let impl_params = if params.is_empty() {
                "'__reflectapi_de".to_owned()
            } else {
                format!("'__reflectapi_de, {params}")
            };
            let bounds = self
                .parameters
                .iter()
                .map(|param| format!("{param}: serde::Deserialize<'__reflectapi_de>"))
                .collect::<Vec<_>>();
            let where_clause = if bounds.is_empty() {
                String::new()
            } else {
                format!(" where {}", bounds.join(", "))
            };
            let type_params = if params.is_empty() {
                String::new()
            } else {
                format!("<{params}>")
            };
            let mut out = format!(
                "\n#[allow(deprecated)]\nimpl<{impl_params}> serde::Deserialize<'__reflectapi_de> for {}{type_params}{where_clause} {{\n\
                     fn deserialize<{deserializer_type}>(deserializer: {deserializer_type}) -> std::result::Result<Self, {deserializer_type}::Error>\n\
                     where {deserializer_type}: serde::Deserializer<'__reflectapi_de> {{\n\
                         let raw = <reflectapi::rt::serde_json::Value as serde::Deserialize>::deserialize(deserializer)?;\n",
                self.base_name,
            );
            let tag_expression = match &self.representation {
                crate::Representation::External => {
                    "match &raw {\n\
                         reflectapi::rt::serde_json::Value::String(tag) => tag.clone(),\n\
                         reflectapi::rt::serde_json::Value::Object(fields) if fields.len() == 1 => fields.keys().next().unwrap().clone(),\n\
                         _ => return Err(serde::de::Error::custom(\"externally tagged enum requires a string or a single-key object\")),\n\
                     }"
                        .to_owned()
                }
                crate::Representation::Internal { tag }
                | crate::Representation::Adjacent { tag, .. } => format!(
                    "raw.as_object().and_then(|fields| fields.get({tag:?})).and_then(reflectapi::rt::serde_json::Value::as_str)\n\
                     .ok_or_else(|| serde::de::Error::custom(\"missing or non-string enum discriminator\"))?.to_owned()"
                ),
                crate::Representation::None => {
                    anyhow::bail!("open enum cannot use untagged representation")
                }
            };
            writeln!(out, "let tag = {tag_expression};").unwrap();
            if !self.variants.is_empty() {
                write!(
                    out,
                    "#[derive(serde::Deserialize)]\n\
                     {}enum {helper_type}{type_params} {{\n",
                    self.render_attributes(),
                )
                .unwrap();
                for variant in &self.variants {
                    writeln!(out, "{}", variant.render(false)?).unwrap();
                }
                out.push_str("}\n");
            }
            writeln!(out, "match tag.as_str() {{").unwrap();
            if !self.variants.is_empty() {
                let known_tags = self
                    .variants
                    .iter()
                    .map(|variant| format!("{:?}", variant.serde_name))
                    .collect::<Vec<_>>()
                    .join(" | ");
                write!(
                    out,
                    "{known_tags} => {{\n\
                     let known: {helper_type}{type_params} = serde::Deserialize::deserialize(raw).map_err(serde::de::Error::custom)?;\n\
                     Ok(match known {{\n",
                )
                .unwrap();
                for variant in &self.variants {
                    writeln!(
                        out,
                        "{helper_type}::{name}{pattern} => Self::{name}{constructor},",
                        name = variant.name,
                        pattern = variant.match_pattern(),
                        constructor = variant.match_constructor(),
                    )
                    .unwrap();
                }
                out.push_str("})\n},\n");
            }
            write!(
                out,
                "_ => Ok(Self::{unknown_name} {{ tag, raw }}),\n\
                 }}\n\
                 }}\n\
                 }}\n"
            )
            .unwrap();
            Ok(out)
        }

        fn render_open_serialize(&self, unknown_name: &str) -> anyhow::Result<String> {
            let serializer_type = self.private_type_name("__ReflectapiSerializer");
            let helper_type = self.private_type_name("__ReflectapiKnown");
            let params = self.parameters.join(", ");
            let type_params = if params.is_empty() {
                String::new()
            } else {
                format!("<{params}>")
            };
            let bounds = self
                .parameters
                .iter()
                .map(|param| format!("{param}: serde::Serialize"))
                .collect::<Vec<_>>();
            let where_clause = if bounds.is_empty() {
                String::new()
            } else {
                format!(" where {}", bounds.join(", "))
            };
            let mut out = format!(
                "\n#[allow(deprecated)]\nimpl{type_params} serde::Serialize for {}{type_params}{where_clause} {{\n\
                 fn serialize<{serializer_type}>(&self, serializer: {serializer_type}) -> std::result::Result<{serializer_type}::Ok, {serializer_type}::Error>\n\
                 where {serializer_type}: serde::Serializer {{\n",
                self.base_name,
            );
            if self.variants.is_empty() {
                write!(
                    out,
                    "let Self::{unknown_name} {{ raw, .. }} = self;\n\
                     serde::Serialize::serialize(raw, serializer)\n\
                     }}\n\
                     }}\n"
                )
                .unwrap();
                return Ok(out);
            }

            let has_fields = self
                .variants
                .iter()
                .any(|variant| !variant.fields.is_empty());
            let helper_params = match (has_fields, params.is_empty()) {
                (true, true) => "<'__reflectapi_ref>".to_owned(),
                (true, false) => format!("<'__reflectapi_ref, {params}>"),
                (false, true) => String::new(),
                (false, false) => type_params.clone(),
            };
            write!(
                out,
                "match self {{\n\
                 Self::{unknown_name} {{ raw, .. }} => serde::Serialize::serialize(raw, serializer),\n\
                 _ => {{\n\
                 #[derive(serde::Serialize)]\n\
                 {}enum {helper_type}{helper_params} {{\n",
                self.render_attributes(),
            )
            .unwrap();
            for variant in &self.variants {
                writeln!(out, "{}", variant.render_reference()?).unwrap();
            }
            out.push_str("}\nlet known = match self {\n");
            for variant in &self.variants {
                writeln!(
                    out,
                    "Self::{name}{pattern} => {helper_type}::{name}{constructor},",
                    name = variant.name,
                    pattern = variant.match_pattern(),
                    constructor = variant.match_constructor(),
                )
                .unwrap();
            }
            write!(
                out,
                "Self::{unknown_name} {{ .. }} => unreachable!(),\n\
                 }};\n\
                 serde::Serialize::serialize(&known, serializer)\n\
                 }}\n\
                 }}\n\
                 }}\n\
                 }}\n"
            )
            .unwrap();
            Ok(out)
        }
    }

    pub(super) struct __Variant {
        pub name: String,
        pub serde_name: String,
        pub description: String,
        pub deprecated: Option<String>,
        pub fields: Vec<__Field>,
        pub discriminant: Option<isize>,
        pub untagged: bool,
        pub other: bool,
    }

    impl __Variant {
        fn render_plain(&self) -> anyhow::Result<String> {
            let brackets = self.render_brackets();
            let deprecated = self
                .deprecated
                .as_ref()
                .map_or_else(String::new, |attribute| format!("{attribute}\n    "));
            let fields = self
                .fields
                .iter()
                .map(__Field::render_plain)
                .collect::<Vec<_>>();
            let body = if fields.is_empty() {
                String::new()
            } else {
                format!("\n        {},\n    ", fields.join(",\n        "))
            };
            Ok(format!(
                "{}{}{}{}{}{}{},",
                self.description,
                deprecated,
                self.name,
                brackets.0,
                body,
                brackets.1,
                self.discriminant
                    .map(|value| format!(" = {value}"))
                    .unwrap_or_default(),
            ))
        }

        pub fn render(&self, preserve_other: bool) -> anyhow::Result<String> {
            Ok(format!(
                "{}{}{},",
                self.description,
                self.render_attributes(preserve_other),
                self.render_self()?,
            ))
        }

        fn render_reference(&self) -> anyhow::Result<String> {
            let rendered_fields = self
                .fields
                .iter()
                .map(__Field::render_reference)
                .collect::<Vec<_>>();
            let body = if rendered_fields.is_empty() {
                String::new()
            } else if self.is_tuple() {
                format!("({})", rendered_fields.join(", "))
            } else {
                format!(" {{ {} }}", rendered_fields.join(", "))
            };
            Ok(format!(
                "{}{}{body},",
                self.render_attributes(false),
                self.name,
            ))
        }

        fn render_self(&self) -> anyhow::Result<String> {
            let brakets = self.render_brackets();
            let r = format!(
                "{}{}{}{}{}",
                self.name,
                brakets.0,
                self.render_fields()?,
                brakets.1,
                self.discriminant
                    .map(|d| format!(" = {d}"))
                    .unwrap_or_default()
            );
            Ok(r)
        }

        fn render_attributes(&self, preserve_other: bool) -> String {
            let mut attrs = vec![];
            if self.serde_name != self.name {
                attrs.push(format!("rename = \"{}\"", self.serde_name));
            }
            if self.untagged {
                attrs.push("untagged".into());
            }
            if preserve_other && self.other {
                attrs.push("other".into());
            }
            let mut out = if attrs.is_empty() {
                String::new()
            } else {
                format!("#[serde({})]\n    ", attrs.join(", "))
            };
            if let Some(deprecated) = &self.deprecated {
                out.push_str(deprecated);
                out.push_str("\n    ");
            }
            out
        }

        fn render_fields(&self) -> anyhow::Result<String> {
            let mut rendered_fields = Vec::new();
            for field in self.fields.iter() {
                rendered_fields.push(field.render());
            }
            if rendered_fields.is_empty() {
                Ok("".into())
            } else {
                Ok(format!(
                    "\n        {},\n    ",
                    rendered_fields.join(",\n    ")
                ))
            }
        }

        fn render_brackets(&self) -> (&'static str, &'static str) {
            if self.fields.is_empty() {
                ("", "")
            } else if self.is_tuple() {
                ("(", ")")
            } else {
                (" {", "}")
            }
        }

        fn is_tuple(&self) -> bool {
            self.fields.iter().all(|f| f.is_unnamed())
        }

        fn match_pattern(&self) -> String {
            if self.fields.is_empty() {
                String::new()
            } else if self.is_tuple() {
                format!(
                    "({})",
                    (0..self.fields.len())
                        .map(|index| format!("field_{index}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            } else {
                format!(
                    "{{ {} }}",
                    self.fields
                        .iter()
                        .map(|field| field.name.clone())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            }
        }

        fn match_constructor(&self) -> String {
            self.match_pattern()
        }
    }

    #[derive(Clone)]
    pub(super) struct __Field {
        pub name: String,
        pub serde_name: String,
        /// Rendered `#[deprecated(..)]` attribute
        pub deprecated: Option<String>,
        pub description: String,
        pub type_: String,
        pub optional: bool,
        pub flatten: bool,
        pub public: bool,
    }

    impl __Field {
        fn render_plain(&self) -> String {
            if self.is_unnamed() {
                format!(
                    "{}{}{}{}",
                    self.description,
                    self.render_deprecation(),
                    self.render_visibility_modifier(),
                    self.type_
                )
            } else {
                format!(
                    "{}{}{}{}: {}",
                    self.description,
                    self.render_deprecation(),
                    self.render_visibility_modifier(),
                    self.name,
                    self.type_,
                )
            }
        }

        fn is_unnamed(&self) -> bool {
            self.name.parse::<u64>().is_ok()
        }

        fn render_visibility_modifier(&self) -> &'static str {
            if self.public {
                "pub "
            } else {
                ""
            }
        }

        fn render_attributes(&self) -> String {
            let mut serde_attrs = vec![];
            if self.serde_name != self.name {
                serde_attrs.push(format!("rename = \"{}\"", self.serde_name));
            }

            if self.optional {
                serde_attrs.push("default = \"Default::default\"".into());

                if self.type_.starts_with("reflectapi::Option<") {
                    serde_attrs
                        .push("skip_serializing_if = \"reflectapi::Option::is_undefined\"".into());
                }
                if self.type_.starts_with("std::option::Option<") {
                    serde_attrs
                        .push("skip_serializing_if = \"std::option::Option::is_none\"".into());
                }
                if self.type_ == "std::tuple::Tuple0" {
                    serde_attrs.push("skip_serializing".into());
                }
                if self.type_.starts_with("std::string::String") {
                    serde_attrs
                        .push("skip_serializing_if = \"std::string::String::is_empty\"".into());
                }
                if self.type_.starts_with("std::vec::Vec<") {
                    serde_attrs.push("skip_serializing_if = \"std::vec::Vec::is_empty\"".into());
                }
                if self.type_.starts_with("std::collections::") {
                    let type_without_generics = self.type_.split('<').next().unwrap();
                    serde_attrs.push(format!(
                        "skip_serializing_if = \"{type_without_generics}::is_empty\""
                    ));
                }
            }
            if self.flatten {
                serde_attrs.push("flatten".into());
            }

            let mut out = String::new();
            if !serde_attrs.is_empty() {
                out.push_str("#[serde(");
                out.push_str(&serde_attrs.join(", "));
                out.push_str(")]\n    ");
            }

            out.push_str(&self.render_deprecation());

            out
        }

        fn render_deprecation(&self) -> String {
            self.deprecated
                .as_ref()
                .map_or_else(String::new, |attribute| format!("{attribute}\n    "))
        }

        pub fn render(&self) -> String {
            if self.is_unnamed() {
                format!(
                    "{}{}{}{}",
                    self.description,
                    self.render_attributes(),
                    self.render_visibility_modifier(),
                    self.type_
                )
            } else {
                format!(
                    "{}{}{}{}: {}",
                    self.description,
                    self.render_attributes(),
                    self.render_visibility_modifier(),
                    self.name,
                    self.type_,
                )
            }
        }

        fn render_reference(&self) -> String {
            let attributes = self.render_attributes();
            if self.is_unnamed() {
                format!("{attributes}&'__reflectapi_ref {}", self.type_)
            } else {
                format!(
                    "{attributes}{}: &'__reflectapi_ref {}",
                    self.name, self.type_
                )
            }
        }
    }

    pub(super) struct __Alias {
        pub name: String,
        pub description: String,
        pub type_: String,
    }

    impl __Alias {
        pub fn render(&self) -> String {
            format!(
                "\n{}pub type {} = {};",
                self.description, self.name, self.type_
            )
        }
    }

    pub(super) struct __Unit {
        pub name: String,
        pub description: String,
        pub is_input_type: bool,
        pub is_output_type: bool,
        pub is_error_type: bool,
        pub codegen_config: reflectapi_schema::RustTypeCodegenConfig,
        pub base_derives: BTreeSet<String>,
    }

    impl __Unit {
        fn render_attributes_derive(&self) -> String {
            let mut attrs = self.codegen_config.additional_derives.clone();
            attrs.extend(self.base_derives.iter().cloned());
            if self.is_input_type {
                attrs.insert("serde::Serialize".into());
            }
            if self.is_output_type {
                attrs.insert("serde::Deserialize".into());
            }
            if attrs.is_empty() {
                "".into()
            } else {
                format!(
                    "#[derive({})]",
                    attrs.into_iter().collect::<Vec<_>>().join(", ")
                )
            }
        }

        pub fn render(&self) -> String {
            let mut out = format!(
                "\n{}{}\npub struct {};\n",
                self.description,
                self.render_attributes_derive(),
                self.name,
            );

            if self.is_error_type {
                write!(
                    out,
                    "\nimpl std::fmt::Display for {} {{\n\
                         fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {{\n\
                             write!(f, \"{}\")\n\
                         }}\n\
                     }}\n\n\
                     impl std::error::Error for {} {{}}\n",
                    self.name, self.name, self.name,
                )
                .unwrap();
            }
            out
        }
    }

    pub(super) struct __FunctionImplementationTemplate {
        pub name: String,
        pub description: String,
        pub deprecated: Option<String>,
        pub attributes: String,
        pub path: String,
        pub input_type: String,
        pub input_headers: String,
        pub output_type: String,
        pub error_type: String,
    }

    impl __FunctionImplementationTemplate {
        pub fn render(&self) -> String {
            let mut out = String::new();
            if let Some(deprecated) = &self.deprecated {
                write!(out, "        {deprecated}").unwrap();
            }
            write!(
                out,
                "        {}{}pub async fn {}(&self, input: {}, headers: {})\n\
                     -> Result<{}, reflectapi::rt::Error<{}, C::Error>> {{\n\
                         reflectapi::rt::__request_impl(&self.client, \"{}\", input, headers).await\n\
                     }}",
                self.description,
                self.attributes,
                self.name,
                self.input_type,
                self.input_headers,
                self.output_type,
                self.error_type,
                self.path,
            )
            .unwrap();
            out
        }
    }

    pub(super) struct __StreamFunctionImplementationTemplate {
        pub name: String,
        pub description: String,
        pub deprecated: Option<String>,
        pub attributes: String,
        pub path: String,
        pub input_type: String,
        pub input_headers: String,
        pub item_type: String,
        pub error_type: String,
    }

    impl __StreamFunctionImplementationTemplate {
        pub fn render(&self) -> String {
            let mut out = String::new();
            if let Some(deprecated) = &self.deprecated {
                write!(out, "        {deprecated}").unwrap();
            }
            write!(
                out,
                "        {}{}pub async fn {}(&self, input: {}, headers: {})\n\
                     -> reflectapi::rt::StreamResponse<{}, {}, C::Error>\n\
                     where C::Error: reflectapi::rt::MaybeSend + 'static {{\n\
                         reflectapi::rt::__stream_request_impl(&self.client, \"{}\", input, headers).await\n\
                     }}",
                self.description,
                self.attributes,
                self.name,
                self.input_type,
                self.input_headers,
                self.item_type,
                self.error_type,
                self.path,
            )
            .unwrap();
            out
        }
    }

    pub(super) enum __FunctionImpl {
        Complete(__FunctionImplementationTemplate),
        Stream(__StreamFunctionImplementationTemplate),
    }

    impl __FunctionImpl {
        pub fn render(&self) -> String {
            match self {
                __FunctionImpl::Complete(f) => f.render(),
                __FunctionImpl::Stream(f) => f.render(),
            }
        }
    }

    pub(super) struct __InterfaceImplementationTemplate {
        pub name: String,
        pub fields: Vec<__Field>,
        pub functions: Vec<__FunctionImpl>,
    }

    impl __InterfaceImplementationTemplate {
        pub fn render(&self) -> String {
            let mut out = format!(
                "\nimpl<C: reflectapi::rt::Client + Clone> {} {{\n\
                     pub fn new(client: C) -> Self {{\n\
                         Self {{",
                self.name,
            );
            for field in &self.fields {
                write!(
                    out,
                    "\n            {}: {}::new(client.clone()),",
                    field.name, field.type_
                )
                .unwrap();
            }
            out.push_str(
                "\n            client,\n\
                         }\n\
                     }",
            );
            for func in &self.functions {
                write!(out, "\n    {}", func.render()).unwrap();
            }
            out.push_str("\n}");
            out
        }
    }
}

struct __FunctionGroup {
    parent: Vec<String>,
    functions: Vec<String>,
    subgroups: IndexMap<String, __FunctionGroup>,
}

fn __function_groups_from_function_names(function_names: Vec<String>) -> __FunctionGroup {
    let mut root_group = __FunctionGroup {
        parent: vec![],
        functions: vec![],
        subgroups: IndexMap::new(),
    };
    for function_name in function_names {
        let mut group = &mut root_group;
        let mut parts = function_name.split('.').collect::<Vec<_>>();
        parts.pop().unwrap();
        let mut parent = vec![];
        for part in parts {
            group = group
                .subgroups
                .entry(part.into())
                .or_insert(__FunctionGroup {
                    parent: parent.clone(),
                    functions: vec![],
                    subgroups: IndexMap::new(),
                });
            parent.push(part.into());
        }
        group.functions.push(function_name);
    }
    root_group
}

enum __FunctionOutput {
    Complete { output_type: String },
    Stream { item_type: String },
}

struct __FunctionSignature {
    input_type: String,
    input_headers: String,
    output: __FunctionOutput,
    error_type: String,
}

fn __function_signature(
    function: &Function,
    schema: &crate::Schema,
    implemented_types: &HashMap<String, String>,
) -> __FunctionSignature {
    let with_prefix = |name: &str| -> String { name.replace("super::", "super::types::") };

    let input_type = if let Some(input_type) = function.input_type.as_ref() {
        with_prefix(&__type_ref_to_ts_ref(
            input_type,
            schema,
            implemented_types,
            1,
            None,
        ))
    } else {
        "reflectapi::Empty".into()
    };
    let input_headers = if let Some(input_headers) = function.input_headers.as_ref() {
        with_prefix(&__type_ref_to_ts_ref(
            input_headers,
            schema,
            implemented_types,
            1,
            None,
        ))
    } else {
        "reflectapi::Empty".into()
    };
    let output = match &function.output_type {
        OutputType::Complete {
            output_type: Some(output_type),
        } => __FunctionOutput::Complete {
            output_type: with_prefix(&__type_ref_to_ts_ref(
                output_type,
                schema,
                implemented_types,
                1,
                None,
            )),
        },
        OutputType::Complete { output_type: None } => __FunctionOutput::Complete {
            output_type: "reflectapi::Empty".into(),
        },
        OutputType::Stream { item_type } => __FunctionOutput::Stream {
            item_type: with_prefix(&__type_ref_to_ts_ref(
                item_type,
                schema,
                implemented_types,
                1,
                None,
            )),
        },
    };
    let error_type = if let Some(error_type) = function.error_type.as_ref() {
        with_prefix(&__type_ref_to_ts_ref(
            error_type,
            schema,
            implemented_types,
            1,
            None,
        ))
    } else {
        "reflectapi::Empty".into()
    };

    __FunctionSignature {
        input_type,
        input_headers,
        output,
        error_type,
    }
}

fn __interface_types_from_function_group(
    name: String,
    group: &__FunctionGroup,
    schema: &crate::Schema,
    implemented_types: &HashMap<String, String>,
    functions_by_name: &IndexMap<String, &Function>,
    config: &Config,
) -> Vec<String> {
    fn __struct_name_from_parent_name_and_name(parent: &[String], name: &str) -> String {
        if parent.is_empty() {
            return __function_name_for_type_name(name);
        }
        __function_name_for_type_name(&format!("{}_{}", parent.join("_"), name))
    }

    let mut type_template = templates::__Struct {
        name: format!(
            "{}Interface<C: reflectapi::rt::Client + Clone>",
            __struct_name_from_parent_name_and_name(&group.parent, &name)
        ),
        description: "".into(),
        fields: Default::default(),
        is_tuple: false,
        is_input_type: false,
        is_output_type: false,
        is_error_type: false,
        codegen_config: Default::default(),
        base_derives: BTreeSet::from_iter(["Debug".into()]),
    };
    let mut interface_implementation = templates::__InterfaceImplementationTemplate {
        name: format!(
            "{}Interface<C>",
            __struct_name_from_parent_name_and_name(&group.parent, &name)
        ),
        fields: vec![],
        functions: vec![],
    };

    for (subgroup_name, subgroup) in group.subgroups.iter() {
        type_template.fields.push(templates::__Field {
            name: __function_name_for_field_name(subgroup_name),
            serde_name: __function_name_for_field_name(subgroup_name),
            deprecated: None,
            description: "".into(),
            type_: format!(
                "{}Interface<C>",
                __struct_name_from_parent_name_and_name(&subgroup.parent, subgroup_name)
            ),
            optional: false,
            flatten: false,
            public: true,
        });
        interface_implementation.fields.push(templates::__Field {
            name: __function_name_for_field_name(subgroup_name),
            serde_name: __function_name_for_field_name(subgroup_name),
            deprecated: None,
            description: "".into(),
            type_: format!(
                "{}Interface",
                __struct_name_from_parent_name_and_name(&subgroup.parent, subgroup_name)
            ),
            optional: false,
            flatten: false,
            public: true,
        });
    }
    type_template.fields.push(templates::__Field {
        name: "client".into(),
        deprecated: None,
        serde_name: "client".into(),
        description: "".into(),
        type_: "C".into(),
        optional: false,
        flatten: false,
        public: false,
    });

    for function_name in group.functions.iter() {
        let function = functions_by_name.get(function_name).unwrap();
        let sig = __function_signature(function, schema, implemented_types);
        let path = format!("{}/{}", function.path, function.name);
        let name = __function_name_for_field_name(
            function.name.split('.').next_back().unwrap_or_default(),
        );
        // skip_all: request bodies must not be recorded into span fields —
        // `input` may carry credentials (passwords, tokens) whose `Debug`
        // output would land in logs in cleartext.
        let attributes = if config.instrument {
            format!(r#"#[tracing::instrument(name = "{path}", skip_all)]"#)
        } else {
            String::new()
        };
        let description = __doc_to_ts_comments(function.description.as_str(), 4);
        let deprecated = __deprecated_attribute(function.deprecation());

        let func_impl = match sig.output {
            __FunctionOutput::Complete { output_type } => {
                templates::__FunctionImpl::Complete(templates::__FunctionImplementationTemplate {
                    name,
                    deprecated,
                    attributes,
                    description,
                    path,
                    input_type: sig.input_type,
                    input_headers: sig.input_headers,
                    output_type,
                    error_type: sig.error_type,
                })
            }
            __FunctionOutput::Stream { item_type } => templates::__FunctionImpl::Stream(
                templates::__StreamFunctionImplementationTemplate {
                    name,
                    deprecated,
                    attributes,
                    description,
                    path,
                    input_type: sig.input_type,
                    input_headers: sig.input_headers,
                    item_type,
                    error_type: sig.error_type,
                },
            ),
        };
        interface_implementation.functions.push(func_impl);
    }

    let mut result = vec![type_template.render(), interface_implementation.render()];

    // For the top-level interface only, emit convenience constructors
    // that hide the runtime adapter for built-in transports. With these,
    // callers get the pre-refactor ergonomics back —
    // `Interface::try_new(reqwest::Client::new(), base_url)` — without
    // ever naming `ReqwestClient`.
    if group.parent.is_empty() && name.is_empty() {
        result.push(__top_level_convenience_constructors());
    }

    for (subgroup_name, subgroup) in group.subgroups.iter() {
        result.extend(__interface_types_from_function_group(
            subgroup_name.clone(),
            subgroup,
            schema,
            implemented_types,
            functions_by_name,
            config,
        ));
    }
    result
}

fn __top_level_convenience_constructors() -> String {
    // Static — same shape for every generated client. We only emit the
    // bare-reqwest specialisation: a second `try_new` targeting
    // `reqwest_middleware::ClientWithMiddleware` would create a method-
    // resolution ambiguity at call sites like `Client::try_new(...)`.
    // Middleware users go one level deeper:
    //     Interface::new(reflectapi::rt::ReqwestClient::try_new(mw, url)?)
    //
    // Gated on the generated crate's own `reqwest` feature; it should
    // re-export `reflectapi/reqwest` so the type names resolve.
    r#"
#[cfg(feature = "reqwest")]
impl Interface<reflectapi::rt::ReqwestClient<reqwest::Client>> {
    /// Convenience: build the client backed by a bare `reqwest::Client`
    /// and the given base URL. Hides the
    /// [`reflectapi::rt::ReqwestClient`] adapter so callers don't need
    /// to name it.
    pub fn try_new(
        client: reqwest::Client,
        base_url: reflectapi::rt::Url,
    ) -> std::result::Result<Self, reflectapi::rt::UrlParseError> {
        Ok(Self::new(reflectapi::rt::ReqwestClient::try_new(client, base_url)?))
    }
}
"#
    .to_owned()
}

fn __modules_from_rendered_types(
    original_type_names: Vec<String>,
    mut rendered_types: HashMap<String, String>,
) -> templates::__Module {
    let mut root_module = templates::__Module {
        name: "types".into(),
        types: vec![],
        submodules: IndexMap::new(),
    };

    for original_type_name in original_type_names {
        let mut module = &mut root_module;
        let mut parts = original_type_name.split("::").collect::<Vec<_>>();
        parts.pop().unwrap();
        for part in parts {
            module = module
                .submodules
                .entry(part.into())
                .or_insert(templates::__Module {
                    name: part.into(),
                    types: vec![],
                    submodules: IndexMap::new(),
                });
        }
        if let Some(rendered_type) = rendered_types.remove(&original_type_name) {
            module.types.push(rendered_type);
        }
    }

    root_module
}

/// Whether the Rust type implements `Default`. Generated structs and enums
/// derive it only when configured to; anything else, including types mapped
/// to an existing Rust type and generic parameters, is assumed to, as serde's
/// `default` attribute then requires.
fn type_implements_default(
    type_ref: &crate::TypeReference,
    schema: &crate::Schema,
    implemented_types: &HashMap<String, String>,
    base_derives: &BTreeSet<String>,
) -> bool {
    let mut type_ref = type_ref;
    while matches!(
        type_ref.name.as_str(),
        "std::boxed::Box" | "std::rc::Rc" | "std::sync::Arc"
    ) {
        match type_ref.type_argument(0) {
            Some(inner) => type_ref = inner,
            None => return true,
        }
    }
    if implemented_types.contains_key(&type_ref.name) {
        return true;
    }
    let derives = |config: &reflectapi_schema::LanguageSpecificTypeCodegenConfig| {
        base_derives.contains("Default") || config.rust.additional_derives.contains("Default")
    };
    match schema
        .input_types
        .get_type(&type_ref.name)
        .or_else(|| schema.output_types.get_type(&type_ref.name))
    {
        Some(crate::Type::Struct(s)) => derives(&s.codegen_config),
        Some(crate::Type::Enum(e)) => derives(&e.codegen_config),
        _ => true,
    }
}

/// A field the server fills with `Default` when its key is missing. When the
/// client's own type can't do the same, it becomes `Option<T>`: `None` leaves
/// the key out and lets the server apply its default.
///
/// A deprecated response field that was relaxed so the client survives its
/// removal has no server default behind it, so it becomes `Option<T>` unless
/// it already is one: `Option<T>` implements `Default` whatever `T` is.
fn optional_field_type(
    type_: String,
    field: &crate::Field,
    relaxed: bool,
    deserialized: bool,
    schema: &crate::Schema,
    implemented_types: &HashMap<String, String>,
    base_derives: &BTreeSet<String>,
) -> String {
    let keeps_type = if relaxed {
        matches!(
            field.type_ref.name.as_str(),
            "std::option::Option" | "reflectapi::Option"
        )
    } else {
        // `#[serde(default)]` needs `Default` only where the client
        // deserializes the type; a request-only type derives `Serialize` alone.
        field.required
            || field.flattened
            || !deserialized
            || type_implements_default(&field.type_ref, schema, implemented_types, base_derives)
    };
    if keeps_type {
        type_
    } else {
        format!("std::option::Option<{type_}>")
    }
}

fn request_field_type_ref<'a>(
    field: &'a crate::Field,
    schema: &crate::Schema,
    is_input_type: bool,
) -> std::borrow::Cow<'a, crate::TypeReference> {
    let contract = crate::codegen::schema::resolve_field_wire_contract(
        crate::codegen::schema::FieldWireFacts::of(field),
        schema,
        // Only the key is read here; the value's nullability isn't.
        crate::codegen::schema::Direction::Both,
    );
    if is_input_type && contract.preserves_absence() && field.type_ref.name == "std::option::Option"
    {
        // A regular Option would serialize both an omitted key and explicit
        // null as None.
        let mut type_ref = field.type_ref.clone();
        type_ref.name = "reflectapi::Option".into();
        std::borrow::Cow::Owned(type_ref)
    } else {
        std::borrow::Cow::Borrowed(&field.type_ref)
    }
}

#[allow(clippy::too_many_arguments)]
fn __render_type(
    config: &Config,
    type_def: &crate::Type,
    schema: &crate::Schema,
    implemented_types: &HashMap<String, String>,
    is_input_type: bool,
    is_output_type: bool,
    is_error_type: bool,
    relaxed_fields: &HashSet<crate::codegen::schema::RelaxedField>,
) -> Result<String, anyhow::Error> {
    let type_name = __type_to_ts_name(type_def);
    let relaxed = |variant: Option<&str>, field: &crate::Field| {
        relaxed_fields.contains(&crate::codegen::schema::RelaxedField {
            type_name: type_def.name().to_owned(),
            variant: variant.map(str::to_owned),
            field: field.name.clone(),
        })
    };
    let type_name_depth = type_def.name().split("::").count() - 1;
    // Whether the client derives `Deserialize` for this type, as the
    // templates decide it.
    let codegen_config = match type_def {
        crate::Type::Struct(s) => &s.codegen_config,
        crate::Type::Enum(e) => &e.codegen_config,
        crate::Type::Primitive(_) => &Default::default(),
    };
    let deserialized = is_output_type
        || config
            .base_derives
            .iter()
            .chain(&codegen_config.rust.additional_derives)
            .any(|derive| derive.rsplit("::").next() == Some("Deserialize"));

    Ok(match type_def {
        crate::Type::Struct(struct_def) => {
            if struct_def.is_unit() {
                let unit_struct_template = templates::__Unit {
                    name: type_name,
                    description: __doc_to_ts_comments(&struct_def.description, 0),
                    is_input_type,
                    is_output_type,
                    is_error_type,
                    codegen_config: struct_def.codegen_config.rust.clone(),
                    base_derives: config.base_derives.clone(),
                };
                unit_struct_template.render()
            } else if struct_def.is_alias() && !struct_def.distinct {
                let field_type_ref = struct_def.fields.iter().next().unwrap().type_ref.clone();
                let alias_template = templates::__Alias {
                    name: type_name,
                    description: __doc_to_ts_comments(&struct_def.description, 0),
                    type_: __type_ref_to_ts_ref(
                        &field_type_ref,
                        schema,
                        implemented_types,
                        type_name_depth,
                        Some(type_def),
                    ),
                };
                alias_template.render()
            } else {
                let interface_template = templates::__Struct {
                    name: type_name,
                    description: __doc_to_ts_comments(&struct_def.description, 0),
                    // A distinct type is a newtype in the client too, which
                    // serde writes as the value it wraps, whether the server's
                    // type is a newtype or a one-field transparent struct.
                    is_tuple: struct_def.is_tuple() || struct_def.distinct,
                    is_input_type,
                    is_output_type,
                    is_error_type,
                    codegen_config: struct_def.codegen_config.rust.clone(),
                    base_derives: config.base_derives.clone(),
                    fields: struct_def
                        .fields
                        .iter()
                        .map(|field| templates::__Field {
                            name: if struct_def.distinct {
                                "0".into()
                            } else {
                                __field_name_to_snake_case(field.name())
                            },
                            serde_name: if struct_def.distinct {
                                "0".into()
                            } else {
                                field.serde_name().into()
                            },
                            description: __doc_to_ts_comments(&field.description, 4),
                            deprecated: __deprecated_attribute(field.deprecation()),
                            type_: optional_field_type(
                                __type_ref_to_ts_ref(
                                    &request_field_type_ref(field, schema, is_input_type),
                                    schema,
                                    implemented_types,
                                    type_name_depth,
                                    Some(type_def),
                                ),
                                field,
                                relaxed(None, field),
                                deserialized,
                                schema,
                                implemented_types,
                                &config.base_derives,
                            ),
                            optional: !field.required,
                            flatten: field.flattened,
                            public: true,
                        })
                        .collect::<Vec<_>>(),
                };
                interface_template.render()
            }
        }
        crate::Type::Enum(enum_def) => {
            let enum_template = templates::__Enum {
                name: type_name,
                base_name: enum_def
                    .name
                    .split("::")
                    .last()
                    .unwrap_or_default()
                    .to_owned(),
                parameters: enum_def.parameters.iter().map(|p| p.name.clone()).collect(),
                description: __doc_to_ts_comments(&enum_def.description, 0),
                representation: enum_def.representation.clone(),
                open: enum_def.open && is_output_type,
                is_input_type,
                is_output_type,
                is_error_type,
                codegen_config: enum_def.codegen_config.rust.clone(),
                base_derives: config.base_derives.clone(),
                variants: enum_def
                    .variants
                    .iter()
                    .map(|variant| templates::__Variant {
                        name: __name_to_pascal_case(variant.name()),
                        serde_name: variant.serde_name().into(),
                        description: __doc_to_ts_comments(&variant.description, 4),
                        deprecated: __deprecated_attribute(variant.deprecation()),
                        fields: variant
                            .fields
                            .iter()
                            .map(|field| templates::__Field {
                                name: __field_name_to_snake_case(field.name()),
                                serde_name: field.serde_name().into(),
                                description: __doc_to_ts_comments(&field.description, 12),
                                deprecated: __deprecated_attribute(field.deprecation()),
                                type_: optional_field_type(
                                    __type_ref_to_ts_ref(
                                        &request_field_type_ref(field, schema, is_input_type),
                                        schema,
                                        implemented_types,
                                        type_name_depth,
                                        Some(type_def),
                                    ),
                                    field,
                                    relaxed(Some(variant.name()), field),
                                    deserialized,
                                    schema,
                                    implemented_types,
                                    &config.base_derives,
                                ),
                                optional: !field.required,
                                flatten: field.flattened,
                                public: false,
                            })
                            .collect::<Vec<_>>(),
                        discriminant: variant.discriminant,
                        untagged: variant.untagged,
                        other: variant.other && is_output_type,
                    })
                    .collect::<Vec<_>>(),
            };
            enum_template.render()?
        }
        crate::Type::Primitive(_) => {
            // do nothing, we will use the primitive types as is
            "".into()
        }
    })
}

fn __type_ref_to_ts_ref(
    type_ref: &crate::TypeReference,
    schema: &crate::Schema,
    implemented_types: &HashMap<String, String>,
    type_name_depth: usize,
    parent: Option<&crate::Type>,
) -> String {
    let with_super_prefix =
        |name: &str| -> String { format!("{}{}", "super::".repeat(type_name_depth), name) };

    if let Some(resolved_type) =
        __resolve_type_ref(type_ref, schema, implemented_types, type_name_depth, parent)
    {
        return resolved_type;
    }

    let mut prefix = schema
        .get_type(type_ref.name())
        .filter(|i| !i.is_primitive())
        .map(|_| with_super_prefix(""))
        .unwrap_or_default();

    if super::is_reflectapi_type(type_ref.name()) {
        prefix = "".into();
    }

    format!(
        "{}{}{}",
        prefix,
        type_ref.name,
        __type_args_to_ts_ref(
            &type_ref.arguments,
            schema,
            implemented_types,
            type_name_depth,
            parent
        )
    )
}

fn __type_args_to_ts_ref(
    type_params: &[crate::TypeArgument],
    schema: &crate::Schema,
    implemented_types: &HashMap<String, String>,
    type_name_depth: usize,
    parent: Option<&crate::Type>,
) -> String {
    let p = type_params
        .iter()
        .map(|argument| {
            __type_arg_to_ts_ref(argument, schema, implemented_types, type_name_depth, parent)
        })
        .collect::<Vec<_>>()
        .join(", ");
    if p.is_empty() {
        p
    } else {
        format!("<{p}>")
    }
}

/// A type argument as Rust writes it: a type, or a const generic's value as a literal.
fn __type_arg_to_ts_ref(
    argument: &crate::TypeArgument,
    schema: &crate::Schema,
    implemented_types: &HashMap<String, String>,
    type_name_depth: usize,
    parent: Option<&crate::Type>,
) -> String {
    match argument {
        crate::TypeArgument::Type(type_ref) => {
            __type_ref_to_ts_ref(type_ref, schema, implemented_types, type_name_depth, parent)
        }
        crate::TypeArgument::Const(value) => value.to_string(),
        _ => unimplemented!("a type argument this generator doesn't know: {argument:?}"),
    }
}

fn __type_to_ts_name(type_def: &crate::Type) -> String {
    let n = type_def
        .name()
        .split("::")
        .last()
        .unwrap_or_default()
        .to_string();
    let p = __type_params_to_ts_name(type_def.parameters());
    format!("{n}{p}")
}

fn __type_params_to_ts_name(type_params: std::slice::Iter<'_, crate::TypeParameter>) -> String {
    let p = type_params
        .map(|type_param| type_param.name.clone())
        .collect::<Vec<_>>()
        .join(", ");
    if p.is_empty() {
        p
    } else {
        format!("<{p}>")
    }
}

fn __resolve_type_ref(
    type_ref: &crate::TypeReference,
    schema: &crate::Schema,
    implemented_types: &HashMap<String, String>,
    type_name_depth: usize,
    parent: Option<&crate::Type>,
) -> Option<String> {
    let type_def = schema.get_type(type_ref.name())?;

    if let Some(parent) = parent {
        if type_ref.arguments.is_empty() && parent.parameters().any(|p| p.name() == type_ref.name) {
            // This is a reference to a type parameter of the containing type
            return Some(type_ref.name.clone());
        }
    }

    let implementation = implemented_types.get(type_ref.name.as_str())?;
    let arguments = type_def
        .parameters()
        .zip(type_ref.arguments.iter())
        .map(|(param, argument)| {
            (
                param.name.as_str(),
                __type_arg_to_ts_ref(argument, schema, implemented_types, type_name_depth, parent),
            )
        })
        .collect::<Vec<_>>();

    Some(super::substitute_type_parameters(
        implementation,
        &arguments,
    ))
}

fn __doc_to_ts_comments(doc: &str, offset: u8) -> String {
    if doc.is_empty() {
        return "".into();
    }

    let offset = " ".repeat(offset as usize);
    let doc = doc.split('\n').collect::<Vec<_>>();
    let sp = if doc.iter().all(|i| i.starts_with(' ')) {
        ""
    } else {
        " "
    };
    let doc = doc
        .iter()
        .map(|line| format!("///{}{}", sp, line.trim_end()))
        .collect::<Vec<_>>()
        .join(format!("\n{offset}").as_str());
    format!("{doc}\n{offset}")
}

fn __build_implemented_types() -> HashMap<String, String> {
    let mut implemented_types = HashMap::new();

    // TODO once the todos below are addressed it would be possible to drop this function completely

    // warning: all generic type parameter names should match reflect defnition coming from
    // the implementation of reflect for standard types

    // TODO this one should probably be defined as primitive type
    implemented_types.insert(
        "std::option::Option".into(),
        "std::option::Option<T>".into(),
    );
    // TODO this one should probably be defined as primitive type
    implemented_types.insert("reflectapi::Option".into(), "reflectapi::Option<T>".into());

    implemented_types.insert("std::array::Array".into(), "[T; N]".into());

    // TODO the following could be declared via type aliases in the generated code or in the reflect api
    implemented_types.insert("std::tuple::Tuple0".into(), "()".into());
    implemented_types.insert("std::tuple::Tuple1".into(), "(T1)".into());
    implemented_types.insert("std::tuple::Tuple2".into(), "(T1, T2)".into());
    implemented_types.insert("std::tuple::Tuple3".into(), "(T1, T2, T3)".into());
    implemented_types.insert("std::tuple::Tuple4".into(), "(T1, T2, T3, T4)".into());
    implemented_types.insert("std::tuple::Tuple5".into(), "(T1, T2, T3, T4, T5)".into());
    implemented_types.insert(
        "std::tuple::Tuple6".into(),
        "(T1, T2, T3, T4, T5, T6)".into(),
    );
    implemented_types.insert(
        "std::tuple::Tuple7".into(),
        "(T1, T2, T3, T4, T5, T6, T7)".into(),
    );
    implemented_types.insert(
        "std::tuple::Tuple8".into(),
        "(T1, T2, T3, T4, T5, T6, T7, T8)".into(),
    );
    implemented_types.insert(
        "std::tuple::Tuple9".into(),
        "(T1, T2, T3, T4, T5, T6, T7, T8, T9)".into(),
    );
    implemented_types.insert(
        "std::tuple::Tuple10".into(),
        "(T1, T2, T3, T4, T5, T6, T7, T8, T9, T10)".into(),
    );
    implemented_types.insert(
        "std::tuple::Tuple11".into(),
        "(T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11)".into(),
    );
    implemented_types.insert(
        "std::tuple::Tuple12".into(),
        "(T1, T2, T3, T4, T5, T6, T7, T8, T9, T10, T11, T12)".into(),
    );

    implemented_types.insert("std::time::Duration".into(), "std::time::Duration".into());

    implemented_types
}

fn __function_name_for_type_name(name: &str) -> String {
    let mut result = String::new();
    let mut capitalize = true;
    for c in name.chars() {
        if c == '-' || c == '_' {
            capitalize = true;
        } else if c == '.' {
            result.push('_');
            capitalize = true;
        } else if capitalize {
            result.push(c.to_ascii_uppercase());
            capitalize = false;
        } else {
            result.push(c);
        }
    }
    result
}

/// Turns an endpoint name segment into a valid Rust identifier for a method or
/// interface field. Keywords become raw identifiers (`r#type`), except the path
/// keywords that cannot be raw identifiers, which get an underscore suffix.
fn __function_name_for_field_name(name: &str) -> String {
    let name = name.replace('-', "_");
    match name.as_str() {
        "self" | "Self" | "crate" | "super" => format!("{name}_"),
        // Reserved since edition 2024, which `check_keyword` does not know about.
        "gen" => format!("r#{name}"),
        _ => check_keyword::CheckKeyword::into_safe(name),
    }
}

fn __name_to_pascal_case(name: &str) -> String {
    let mut result = String::new();
    let mut capitalize = true;
    for c in name.chars() {
        if c == '-' || c == '_' || c == '.' {
            capitalize = true;
        } else if capitalize {
            result.push(c.to_ascii_uppercase());
            capitalize = false;
        } else {
            result.push(c);
        }
    }
    result
}

fn __field_name_to_snake_case(name: &str) -> String {
    let mut result = String::new();
    for c in name.chars() {
        if c.is_ascii_uppercase() {
            if !result.is_empty() {
                result.push('_');
            }
            result.push(c.to_ascii_lowercase());
        } else {
            result.push(c);
        }
    }
    // if rust keyword, add underscore
    if check_keyword::CheckKeyword::is_keyword(&result) {
        format!("{result}_")
    } else {
        result
    }
}

/// `#[deprecated(note = "..")]` with the dates in the note: a date as
/// `since` trips clippy's deny-by-default `deprecated_semver` lint in the
/// crate that compiles the generated client.
fn __deprecated_attribute(deprecation: Option<crate::Deprecation<'_>>) -> Option<String> {
    let message = deprecation?.message();
    Some(if message.is_empty() {
        "#[deprecated]".into()
    } else {
        format!("#[deprecated(note = {message:?})]")
    })
}

#[cfg(test)]
mod tests {
    fn generate(memo_derives: &[&str], base_derives: &[&str]) -> String {
        generate_in("output_types", memo_derives, base_derives)
    }

    fn generate_in(typespace: &str, memo_derives: &[&str], base_derives: &[&str]) -> String {
        let types = serde_json::json!({"types": [
            {"kind": "primitive", "name": "std::string::String"},
            {"kind": "struct", "name": "Memo",
             "codegen_config": {"rust": {"additional_derives": memo_derives}},
             "fields": {"named": [{"name": "text", "required": true, "type": {"name": "std::string::String"}}]}},
            {"kind": "struct", "name": "Request", "fields": {"named": [
                {"name": "memo", "type": {"name": "Memo"}},
                {"name": "text", "type": {"name": "std::string::String"}}
            ]}}
        ]});
        let mut schema = serde_json::json!({"name": "defaults"});
        schema[typespace] = types;
        let schema: crate::Schema = serde_json::from_value(schema).unwrap();
        let mut config = super::Config::default();
        config.format(false).base_derives(
            base_derives
                .iter()
                .map(|derive| derive.to_string())
                .collect(),
        );
        super::generate(schema, &config).unwrap()
    }

    fn memo_field(code: &str) -> &str {
        let start = code.find("pub struct Request").unwrap();
        let end = start + code[start..].find("pub text").unwrap();
        &code[start..end]
    }

    #[test]
    fn an_optional_field_without_default_becomes_an_option() {
        let code = generate(&[], &["Debug"]);
        let memo = memo_field(&code);
        assert!(
            memo.contains("pub memo: std::option::Option<Memo>"),
            "{code}"
        );
        assert!(
            memo.contains("skip_serializing_if = \"std::option::Option::is_none\""),
            "{code}"
        );
        assert!(code.contains("#[serde(default = \"Default::default\", skip_serializing_if = \"std::string::String::is_empty\")]"));
        for code in [
            generate(&["Default"], &["Debug"]),
            generate(&[], &["Debug", "Default"]),
        ] {
            let memo = memo_field(&code);
            assert!(memo.contains("pub memo: Memo,"), "{code}");
            assert!(memo.contains("default = \"Default::default\""), "{code}");
        }
    }

    #[test]
    fn a_request_only_field_keeps_its_type_without_default() {
        // The client only serializes a request type, which needs no `Default`.
        let code = generate_in("input_types", &[], &["Debug"]);
        assert!(memo_field(&code).contains("pub memo: Memo,"), "{code}");
        // Unless the configured derives deserialize it anyway.
        let code = generate_in("input_types", &[], &["Debug", "serde::Deserialize"]);
        assert!(
            memo_field(&code).contains("pub memo: std::option::Option<Memo>"),
            "{code}"
        );
    }
}
