//! A const generic's value is a type argument of its own, `{"const": 3}`, not
//! a reference to a type named `"3"`.

use reflectapi_schema::{Schema, TypeArgument, TypeParameter, TypeReference};
use serde_json::json;

fn array_of_three_bytes() -> TypeReference {
    TypeReference::new(
        "std::array::Array",
        vec!["u8".into(), TypeArgument::Const(3)],
    )
}

#[test]
fn a_value_is_written_as_const() {
    assert_eq!(
        serde_json::to_value(array_of_three_bytes()).unwrap(),
        json!({"name": "std::array::Array", "arguments": [{"name": "u8"}, {"const": 3}]})
    );
}

#[test]
fn a_value_reads_back() {
    let json = serde_json::to_string(&array_of_three_bytes()).unwrap();
    let type_ref: TypeReference = serde_json::from_str(&json).unwrap();
    assert_eq!(type_ref, array_of_three_bytes());

    let negative = TypeArgument::Const(-1);
    let json = serde_json::to_string(&negative).unwrap();
    assert_eq!(json, r#"{"const":-1}"#);
    assert_eq!(
        serde_json::from_str::<TypeArgument>(&json).unwrap(),
        negative
    );
}

/// Format 1 wrote a value as a reference named by it. No type's name is a
/// number, so such a name reads as the value.
#[test]
fn a_format_1_value_reads_as_a_value() {
    let type_ref: TypeReference = serde_json::from_value(json!({
        "name": "std::array::Array",
        "arguments": [{"name": "u8"}, {"name": "3"}]
    }))
    .unwrap();
    assert_eq!(type_ref, array_of_three_bytes());
}

#[test]
fn a_format_1_schema_with_a_value_reads() {
    let schema: Schema = serde_json::from_value(json!({
        "name": "api",
        "input_types": {"types": [{
            "kind": "struct",
            "name": "Rgb",
            "fields": {"named": [{
                "name": "bytes",
                "type": {"name": "std::array::Array", "arguments": [{"name": "u8"}, {"name": "3"}]},
                "required": true
            }]}
        }]}
    }))
    .unwrap();
    assert_eq!(schema.format_version, 1);
    let rgb = schema.input_types().get_type("Rgb").unwrap();
    let reflectapi_schema::Type::Struct(rgb) = rgb else {
        panic!("not a struct: {rgb:?}");
    };
    assert_eq!(
        rgb.fields().next().unwrap().type_ref,
        array_of_three_bytes()
    );
}

#[test]
fn an_argument_is_a_type_or_a_value() {
    for json in [
        json!({"name": "u8", "const": 3}),
        json!({"const": 3, "arguments": [{"name": "u8"}]}),
        json!({}),
    ] {
        assert!(
            serde_json::from_value::<TypeArgument>(json.clone()).is_err(),
            "{json} read as an argument"
        );
    }
}

/// Only a bare numeric name is format 1's value: one with arguments is a
/// reference, as it always was.
#[test]
fn a_numeric_name_with_arguments_is_still_a_reference() {
    let argument: TypeArgument =
        serde_json::from_value(json!({"name": "3", "arguments": [{"name": "u8"}]})).unwrap();
    assert_eq!(
        argument,
        TypeArgument::Type(TypeReference::new("3", vec!["u8".into()]))
    );
}

/// The visitor, which renames run on, passes over values.
#[test]
fn a_rename_leaves_values_alone() {
    let mut rgb = reflectapi_schema::Struct::new("Rgb");
    rgb.fields = reflectapi_schema::Fields::Named(vec![reflectapi_schema::Field::new(
        "bytes".into(),
        array_of_three_bytes(),
    )]);
    let mut schema = Schema::new();
    schema.input_types.insert_type(rgb.into());
    schema.rename_types("3", "Renamed");
    let Some(reflectapi_schema::Type::Struct(rgb)) = schema.input_types().get_type("Rgb") else {
        panic!("Rgb is missing");
    };
    assert_eq!(
        rgb.fields().next().unwrap().type_ref,
        array_of_three_bytes()
    );
}

/// A const parameter says the type of the value it takes.
#[test]
fn a_const_parameter_is_written_with_its_type() {
    let parameter = TypeParameter::from("N").with_const("usize".into());
    let json = serde_json::to_value(&parameter).unwrap();
    assert_eq!(json, json!({"name": "N", "const": {"name": "usize"}}));
    let read: TypeParameter = serde_json::from_value(json).unwrap();
    assert_eq!(read.const_type().map(|t| t.name()), Some("usize"));

    let plain: TypeParameter = serde_json::from_value(json!({"name": "T"})).unwrap();
    assert_eq!(plain.const_type(), None);
    assert_ne!(plain, TypeParameter::from("T").with_const("usize".into()));
}
