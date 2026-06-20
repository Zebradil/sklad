//! JSON-Schema post-processing for advertised tool schemas.
//!
//! `schemars` (via rmcp's hardcoded `draft2020_12` generator) emits non-scalar
//! parameter types — enums like `Kind`/`PriorityArg`, untagged enums like
//! `ParentRef`, structs like `Patch` — as `{"$ref":"#/$defs/<Name>"}` with the
//! real subschema parked under a top-level `$defs` table.
//!
//! Claude.ai's MCP connector does **not** resolve `$defs`/`$ref`. A referenced
//! scalar enum (e.g. `kind`) loses its `type`, so the connector ships a
//! placeholder `true` and the call fails with
//! `-32602 invalid type: boolean true`. Object refs are similarly opaque.
//!
//! [`inline_defs`] rewrites a schema so every `$ref` is replaced by a deep copy
//! of its target and the `$defs` table is dropped — yielding fully
//! self-contained schemas that any client can consume without ref resolution.

use serde_json::{Map, Value};

/// Maximum `$ref` resolution depth. Our parameter schemas are shallow; this is
/// purely a backstop against a pathological/recursive schema.
const MAX_DEPTH: usize = 32;

/// Return a copy of `schema` with all `#/$defs/*` references inlined and the
/// `$defs` table removed. Non-`$defs` schemas are returned structurally
/// unchanged (still deep-copied).
pub fn inline_defs(schema: &Map<String, Value>) -> Map<String, Value> {
    let defs = schema
        .get("$defs")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();

    let mut out = Map::new();
    for (k, v) in schema {
        if k == "$defs" {
            continue;
        }
        out.insert(k.clone(), resolve(v, &defs, &mut Vec::new()));
    }
    out
}

fn resolve(value: &Value, defs: &Map<String, Value>, stack: &mut Vec<String>) -> Value {
    match value {
        Value::Object(obj) => {
            if let Some(name) = obj.get("$ref").and_then(Value::as_str).and_then(ref_name) {
                // Cycle / over-depth guard: emit a permissive empty object so a
                // self-referential type can't blow the stack.
                if stack.len() >= MAX_DEPTH || stack.iter().any(|n| n == name) {
                    return Value::Object(Map::new());
                }
                if let Some(target) = defs.get(name) {
                    stack.push(name.to_owned());
                    let mut resolved = resolve(target, defs, stack);
                    // Overlay any sibling keywords (e.g. a field-level
                    // `description` placed next to `$ref`) onto the resolved
                    // schema; the sibling wins.
                    if let Value::Object(ref mut rmap) = resolved {
                        for (k, v) in obj {
                            if k == "$ref" {
                                continue;
                            }
                            rmap.insert(k.clone(), resolve(v, defs, stack));
                        }
                    }
                    stack.pop();
                    return resolved;
                }
                // Dangling ref: drop it rather than emit an unresolvable schema.
                return Value::Object(Map::new());
            }

            let mut m = Map::new();
            for (k, v) in obj {
                m.insert(k.clone(), resolve(v, defs, stack));
            }
            Value::Object(m)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(|v| resolve(v, defs, stack)).collect()),
        other => other.clone(),
    }
}

/// Extract the definition name from a `#/$defs/<Name>` (or legacy
/// `#/definitions/<Name>`) ref pointer.
fn ref_name(r: &str) -> Option<&str> {
    r.strip_prefix("#/$defs/")
        .or_else(|| r.strip_prefix("#/definitions/"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn obj(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn inlines_scalar_enum_ref_and_drops_defs() {
        let schema = obj(json!({
            "type": "object",
            "properties": {
                "kind": { "$ref": "#/$defs/Kind", "description": "the kind" }
            },
            "$defs": {
                "Kind": { "type": "string", "enum": ["project", "task"] }
            }
        }));
        let out = Value::Object(inline_defs(&schema));
        assert!(out.get("$defs").is_none(), "$defs must be dropped");
        let kind = &out["properties"]["kind"];
        assert!(kind.get("$ref").is_none(), "$ref must be gone");
        assert_eq!(kind["type"], "string");
        assert_eq!(kind["enum"], json!(["project", "task"]));
        // Sibling description preserved.
        assert_eq!(kind["description"], "the kind");
    }

    #[test]
    fn inlines_refs_inside_arrays_and_nested_defs() {
        let schema = obj(json!({
            "properties": {
                "parent": { "$ref": "#/$defs/ParentRef" }
            },
            "$defs": {
                "ParentRef": { "anyOf": [ { "$ref": "#/$defs/ByPath" }, { "type": "object" } ] },
                "ByPath": { "type": "object", "properties": { "path": { "type": "string" } } }
            }
        }));
        let out = Value::Object(inline_defs(&schema));
        let txt = serde_json::to_string(&out).unwrap();
        assert!(!txt.contains("$ref"), "no $ref should remain: {txt}");
        assert!(!txt.contains("$defs"));
        assert_eq!(
            out["properties"]["parent"]["anyOf"][0]["properties"]["path"]["type"],
            "string"
        );
    }

    #[test]
    fn cycle_is_not_infinite() {
        let schema = obj(json!({
            "properties": { "node": { "$ref": "#/$defs/Node" } },
            "$defs": { "Node": { "type": "object", "properties": { "next": { "$ref": "#/$defs/Node" } } } }
        }));
        // Must terminate.
        let out = Value::Object(inline_defs(&schema));
        let txt = serde_json::to_string(&out).unwrap();
        assert!(!txt.contains("$defs"));
    }

    #[test]
    fn no_defs_is_passthrough() {
        let schema = obj(json!({ "type": "object", "properties": { "q": { "type": "string" } } }));
        let out = inline_defs(&schema);
        assert_eq!(
            Value::Object(out),
            json!({ "type": "object", "properties": { "q": { "type": "string" } } })
        );
    }
}
