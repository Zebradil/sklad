//! Regression guard: `kb_list`'s `kind` parameter must be an inline string
//! enum, NOT a JSON-Schema `$ref` into `$defs`. Claude.ai's connector does not
//! resolve `$defs`/`$ref`, so a referenced enum gets shipped as a garbage
//! `true` and the tool fails with `-32602 invalid type: boolean true`.

use kbmcp_domain::entity::Kind;

#[test]
fn kb_list_kind_is_inline_string_enum_no_ref() {
    let schema = serde_json::to_value(schemars::schema_for!(kbmcp_tools::kb::list::Args)).unwrap();

    // No top-level $defs and no $ref on the kind field — the whole point.
    // (Checked structurally, not by substring: the field description itself
    // mentions "$ref"/"$defs".)
    assert!(
        schema.get("$defs").is_none(),
        "kb_list schema must not emit $defs (Claude.ai can't resolve them): {schema}"
    );
    let kind = &schema["properties"]["kind"];
    assert!(
        kind.get("$ref").is_none(),
        "kind must be inline, not a $ref: {kind}"
    );
    assert_eq!(kind["type"], "string", "kind must serialize as a string");

    // The inline enum must list exactly the canonical wire strings.
    let enum_vals: Vec<String> = kind["enum"]
        .as_array()
        .expect("kind must carry an inline `enum`")
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect();
    let expected: Vec<String> = Kind::ALL.iter().map(|k| k.as_str().to_owned()).collect();
    assert_eq!(
        enum_vals, expected,
        "kb_list kind enum drifted from Kind::ALL; update the #[schemars(extend(...))] list"
    );
}
