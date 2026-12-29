//! Checks JSON against the part of JSON Schema the protocol documents use.

use serde_json::Value;

/// Keywords that only describe.
const WORDS: [&str; 6] = ["description", "title", "examples", "format", "contentEncoding", "discriminator"];

/// Checks `value` against `schema`, a schema of the document `doc`. The error says where and why.
pub fn check(doc: &Value, schema: &Value, value: &Value) -> Result<(), String> {
    // The type first: the other keywords read the value as one of it.
    let mut keywords: Vec<_> = schema.as_object().unwrap().iter().collect();
    keywords.sort_by_key(|(key, _)| *key != "type");
    for (key, want) in keywords {
        let bound = |ok: fn(f64, f64) -> bool| ok(value.as_f64().unwrap(), want.as_f64().unwrap());
        let len = |ok: fn(u64, u64) -> bool| {
            let n = value.as_array().map_or_else(|| value.as_str().unwrap().chars().count(), Vec::len);
            ok(n as u64, want.as_u64().unwrap())
        };
        let ok = match key.as_str() {
            "$ref" => {
                let target = doc.pointer(want.as_str().unwrap().trim_start_matches('#')).unwrap();
                check(doc, target, value)?;
                true
            }
            "type" => match want.as_str().unwrap() {
                "object" => value.is_object(),
                "array" => value.is_array(),
                "string" => value.is_string(),
                "boolean" => value.is_boolean(),
                "integer" => value.is_u64() || value.is_i64(),
                "number" => value.is_number(),
                other => panic!("type {other}"),
            },
            "const" => value == want,
            "enum" => want.as_array().unwrap().contains(value),
            "minimum" => bound(|v, w| v >= w),
            "maximum" => bound(|v, w| v <= w),
            "exclusiveMinimum" => bound(|v, w| v > w),
            "minLength" | "minItems" => len(|n, w| n >= w),
            "maxLength" | "maxItems" => len(|n, w| n <= w),
            "required" => want.as_array().unwrap().iter().all(|k| value.get(k.as_str().unwrap()).is_some()),
            "properties" => {
                for (name, s) in want.as_object().unwrap() {
                    if let Some(v) = value.get(name) {
                        check(doc, s, v).map_err(|e| format!("{name}: {e}"))?;
                    }
                }
                true
            }
            "additionalProperties" if want == false => value.as_object().unwrap().keys().all(|k| schema["properties"].get(k).is_some()),
            "items" => {
                for v in value.as_array().unwrap() {
                    check(doc, want, v)?;
                }
                true
            }
            "oneOf" => {
                let results: Vec<_> = want.as_array().unwrap().iter().map(|s| check(doc, s, value)).collect();
                if results.iter().all(Result::is_err) {
                    // The member of the value's own type has the useful reason.
                    return Err(results
                        .into_iter()
                        .filter_map(Result::err)
                        .filter(|e| !e.contains("\"const\""))
                        .collect::<Vec<_>>()
                        .join("; "));
                }
                results.iter().filter(|r| r.is_ok()).count() == 1
            }
            "anyOf" => want.as_array().unwrap().iter().any(|s| check(doc, s, value).is_ok()),
            "allOf" => {
                for s in want.as_array().unwrap() {
                    check(doc, s, value)?;
                }
                true
            }
            "if" => {
                if check(doc, want, value).is_ok() {
                    check(doc, &schema["then"], value)?;
                }
                true
            }
            // The two patterns of the documents are checked where the texts are made.
            "pattern" | "additionalProperties" | "then" => true,
            other if other.starts_with("x-") || WORDS.contains(&other) => true,
            other => panic!("the check does not know {other:?}"),
        };
        if !ok {
            return Err(format!("{key:?} is not met"));
        }
    }
    Ok(())
}

/// [`check`] against the schema named `name`.
pub fn check_named(doc: &Value, name: &str, value: &Value) -> Result<(), String> {
    check(doc, &doc["components"]["schemas"][name], value)
}
