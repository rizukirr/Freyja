use serde_json::{Map, Value};

/// Keywords OpenAI strict mode rejects that only constrain a value.
const STRICT_DROPS: [&str; 5] = [
    "uniqueItems",
    "minProperties",
    "maxProperties",
    "dependentRequired",
    "dependentSchemas",
];
/// Keywords whose value is a schema or a list of schemas.
const SCHEMA_KEYS: [&str; 11] = [
    "items",
    "additionalItems",
    "prefixItems",
    "contains",
    "propertyNames",
    "not",
    "if",
    "then",
    "else",
    "anyOf",
    "allOf",
];
/// Keywords whose values map names to schemas.
const SCHEMA_MAP_KEYS: [&str; 4] = ["properties", "patternProperties", "$defs", "definitions"];

/// Rewrites a JSON Schema into the subset OpenAI strict mode accepts.
pub fn strict_schema(schema: Value) -> Value {
    let mut schema = schema;
    strictify(&mut schema);
    schema
}

fn strictify(value: &mut Value) {
    let Some(map) = value.as_object_mut() else {
        return;
    };
    for key in STRICT_DROPS {
        map.remove(key);
    }
    if let Some(variants) = map.remove("oneOf") {
        map.insert("anyOf".into(), variants);
    }
    if describes_an_object(map) {
        map.insert("additionalProperties".into(), Value::Bool(false));
        require_every_property(map);
    }
    for key in SCHEMA_KEYS {
        if let Some(nested) = map.get_mut(key) {
            strictify_each(nested);
        }
    }
    for key in SCHEMA_MAP_KEYS {
        if let Some(Value::Object(members)) = map.get_mut(key) {
            members.values_mut().for_each(strictify);
        }
    }
}

fn strictify_each(value: &mut Value) {
    match value {
        Value::Array(schemas) => schemas.iter_mut().for_each(strictify),
        other => strictify(other),
    }
}

fn describes_an_object(map: &Map<String, Value>) -> bool {
    match map.get("type") {
        Some(Value::String(name)) => name == "object",
        Some(Value::Array(names)) => names.iter().any(|name| name.as_str() == Some("object")),
        _ => false,
    }
}

fn require_every_property(map: &mut Map<String, Value>) {
    let Some(properties) = map.get("properties").and_then(Value::as_object) else {
        return;
    };
    let names: Vec<String> = properties.keys().cloned().collect();
    let already: Vec<&str> = map
        .get("required")
        .and_then(Value::as_array)
        .map(|required| required.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let newly: Vec<String> = names
        .iter()
        .filter(|name| !already.contains(&name.as_str()))
        .cloned()
        .collect();
    map.insert(
        "required".into(),
        Value::Array(names.into_iter().map(Value::String).collect()),
    );
    let Some(properties) = map.get_mut("properties").and_then(Value::as_object_mut) else {
        return;
    };
    for name in newly {
        if let Some(property) = properties.get_mut(&name) {
            make_nullable(property);
        }
    }
}

fn make_nullable(property: &mut Value) {
    let Some(map) = property.as_object_mut() else {
        return;
    };
    match map.get_mut("type") {
        Some(Value::String(name)) => {
            let single = std::mem::take(name);
            map.insert(
                "type".into(),
                Value::Array(vec![Value::String(single), Value::String("null".into())]),
            );
        }
        Some(Value::Array(names)) if !names.iter().any(|name| name.as_str() == Some("null")) => {
            names.push(Value::String("null".into()))
        }
        _ => {}
    }
}

/// Value constraints Anthropic's grammar rejects. `minItems` is checked on
/// its own, since 0 and 1 are allowed.
const GRAMMAR_DROPS: [&str; 10] = [
    "minimum",
    "maximum",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "multipleOf",
    "minLength",
    "maxLength",
    "maxItems",
    "minContains",
    "maxContains",
];
/// The string formats Anthropic's grammar accepts. A derived schema also
/// names number formats, such as `uint32`, which it rejects.
const GRAMMAR_FORMATS: [&str; 10] = [
    "date-time",
    "time",
    "date",
    "duration",
    "email",
    "hostname",
    "uri",
    "ipv4",
    "ipv6",
    "uuid",
];

/// Rewrites a JSON Schema into the subset Anthropic's structured outputs and
/// strict tools accept: each constraint it rejects is taken out and added to
/// the description, the way Anthropic's own SDKs do, so the model still reads
/// it.
pub(crate) fn grammar_schema(schema: &Value) -> Value {
    let mut schema = schema.clone();
    to_grammar(&mut schema);
    schema
}

fn to_grammar(value: &mut Value) {
    let Some(map) = value.as_object_mut() else {
        return;
    };
    let mut dropped = Map::new();
    for key in GRAMMAR_DROPS {
        if let Some(constraint) = map.remove(key) {
            dropped.insert(key.into(), constraint);
        }
    }
    if map
        .get("minItems")
        .and_then(Value::as_u64)
        .is_some_and(|least| least > 1)
    {
        dropped.insert("minItems".into(), map.remove("minItems").expect("checked"));
    }
    if map
        .get("format")
        .and_then(Value::as_str)
        .is_some_and(|format| !GRAMMAR_FORMATS.contains(&format))
    {
        dropped.insert("format".into(), map.remove("format").expect("checked"));
    }
    if !dropped.is_empty() {
        let note = Value::Object(dropped).to_string();
        let description = match map.get("description").and_then(Value::as_str) {
            Some(text) => format!("{text}\n\n{note}"),
            None => note,
        };
        map.insert("description".into(), Value::String(description));
    }
    for key in SCHEMA_KEYS {
        if let Some(nested) = map.get_mut(key) {
            match nested {
                Value::Array(schemas) => schemas.iter_mut().for_each(to_grammar),
                other => to_grammar(other),
            }
        }
    }
    for key in SCHEMA_MAP_KEYS {
        if let Some(Value::Object(members)) = map.get_mut(key) {
            members.values_mut().for_each(to_grammar);
        }
    }
}

/// The shape a model response must take.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub enum ResponseFormat {
    /// Free-form text.
    Text,
    /// Any valid JSON object.
    JsonObject,
    /// JSON that conforms to a specific schema.
    JsonSchema {
        /// Schema name reported to the provider.
        name: String,
        /// The JSON Schema.
        schema: Value,
        /// Whether the provider must enforce the schema exactly.
        strict: bool,
    },
}

impl ResponseFormat {
    /// A strict JSON schema derived from `T`, so the answer deserializes
    /// into a `T`.
    ///
    /// `T` derives [`schemars::JsonSchema`], from the `schemars` crate, 1.x,
    /// next to `serde::Deserialize`. The schema goes through
    /// [`strict_schema`], so it is the subset every provider enforces, and an
    /// `Option` field is sent as required and nullable. Doc comments on `T`
    /// and its fields become descriptions the model reads.
    ///
    /// ```
    /// use freyja::ResponseFormat;
    /// use schemars::JsonSchema;
    /// use serde::Deserialize;
    ///
    /// /// An invoice found in a text.
    /// #[derive(Deserialize, JsonSchema)]
    /// struct Invoice {
    ///     /// The invoice number, as printed.
    ///     number: String,
    ///     total_cents: u64,
    /// }
    ///
    /// let ResponseFormat::JsonSchema { name, strict, .. } = ResponseFormat::of::<Invoice>() else {
    ///     unreachable!()
    /// };
    /// assert_eq!(name, "Invoice");
    /// assert!(strict);
    /// ```
    pub fn of<T: schemars::JsonSchema>() -> Self {
        let mut schema = serde_json::to_value(schemars::schema_for!(T))
            .expect("a derived schema always serializes");
        // Names the draft, which some providers reject in an output schema.
        if let Some(map) = schema.as_object_mut() {
            map.remove("$schema");
        }
        // OpenAI takes names of letters, digits, `_` and `-`, at most 64.
        let name = T::schema_name()
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .take(64)
            .collect();
        Self::JsonSchema {
            name,
            schema: strict_schema(schema),
            strict: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{grammar_schema, strict_schema};

    #[test]
    fn grammar_schema_moves_rejected_constraints_into_the_description() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "age": {"type": "integer", "format": "uint32", "minimum": 0},
                "when": {"type": "string", "format": "date-time"},
                "tags": {
                    "type": "array",
                    "items": {"type": "string", "maxLength": 5},
                    "minItems": 1,
                    "maxItems": 3,
                },
                "minimum": {"description": "A field named like a keyword.", "type": "string"},
            },
            "$defs": {"Owner": {"type": "number", "multipleOf": 2, "description": "Even."}},
        });
        let sent = grammar_schema(&schema);
        let age = &sent["properties"]["age"];
        assert!(age.get("minimum").is_none() && age.get("format").is_none());
        let note: serde_json::Value =
            serde_json::from_str(age["description"].as_str().unwrap()).unwrap();
        assert_eq!(note, serde_json::json!({"minimum": 0, "format": "uint32"}));
        assert_eq!(sent["properties"]["when"]["format"], "date-time");
        let tags = &sent["properties"]["tags"];
        assert_eq!(tags["minItems"], 1);
        assert!(tags.get("maxItems").is_none());
        assert!(tags["items"].get("maxLength").is_none());
        assert!(
            sent["properties"].get("minimum").is_some(),
            "a field is not a keyword"
        );
        assert_eq!(
            sent["$defs"]["Owner"]["description"],
            "Even.\n\n{\"multipleOf\":2}"
        );
    }
    #[test]
    fn strict_schema_supplies_what_the_endpoint_demands() {
        let schema = strict_schema(
            serde_json::json!({"type":"object","properties":{"name":{"type":"string"}},"required":["name"]}),
        );
        assert_eq!(schema["additionalProperties"], false);
        assert_eq!(schema["required"], serde_json::json!(["name"]));
    }
    #[test]
    fn an_optional_nested_object_is_still_strictified() {
        let schema = strict_schema(
            serde_json::json!({"type":"object","properties":{"inner":{"type":"object","properties":{"a":{"type":"string"}}}},"required":[]}),
        );
        assert_eq!(
            schema["properties"]["inner"]["type"],
            serde_json::json!(["object", "null"])
        );
        assert_eq!(schema["properties"]["inner"]["additionalProperties"], false);
    }
}
