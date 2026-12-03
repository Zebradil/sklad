//! Regression guard: the `kind` parameter of `kb_list` and `kb_create` must be
//! an inline string, NOT a JSON-Schema `$ref` into `$defs`. Claude.ai's
//! connector does not resolve `$defs`/`$ref`, so a referenced enum gets
//! shipped as a garbage `true` and the tool fails with
//! `-32602 invalid type: boolean true`.
//!
//! The allowed values come from the KB's definition at list time; the
//! handler's unit tests check that they land inline in this field.

fn assert_inline_kind(name: &str, schema: serde_json::Value) {
    // Checked structurally, not by substring: field descriptions may mention
    // "$ref"/"$defs".
    assert!(
        schema.get("$defs").is_none(),
        "{name} schema must not emit $defs (Claude.ai can't resolve them): {schema}"
    );
    let kind = &schema["properties"]["kind"];
    assert!(
        kind.get("$ref").is_none(),
        "{name}: kind must be inline, not a $ref: {kind}"
    );
    assert_eq!(kind["type"], "string", "{name}: kind must be a string");
}

#[test]
fn kind_is_an_inline_string_with_no_ref() {
    assert_inline_kind(
        "kb_list",
        serde_json::to_value(schemars::schema_for!(sklad_tools::kb::list::Args)).unwrap(),
    );
    assert_inline_kind(
        "kb_create",
        serde_json::to_value(schemars::schema_for!(sklad_tools::kb::create::Args)).unwrap(),
    );
}
