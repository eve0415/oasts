//! Swagger 2.0 Security Definitions (`2.0#security-definitions-object`, `2.0#security-scheme-object`) become OpenAPI 3.0 Security Schemes (`3.0.4#security-scheme-object`).

use serde_json::{Map, Value};

use super::Converter;
use super::pointer_map::Mode;
use crate::loader::{append_pointer, push_pointer_token};

impl Converter<'_> {
    /// Converts `securityDefinitions` into `components.securitySchemes`, keeping every name as written.
    pub(crate) fn security_definitions(&mut self, definitions: &Value) -> Value {
        let Value::Object(definitions) = definitions else {
            // Not a map of schemes: left for the parser to report.
            return definitions.clone();
        };
        let mut schemes = Map::with_capacity(definitions.len());
        for (name, scheme) in definitions {
            let from = append_pointer("/securityDefinitions", name);
            let to = append_pointer("/components/securitySchemes", name);
            let scheme = self.security_scheme(scheme, &from, &to);
            schemes.insert(name.clone(), scheme);
            self.forward.insert(from, Some(to));
        }
        Value::Object(schemes)
    }

    /// Converts one Security Scheme read at `from` and written at `to`: `basic` becomes HTTP Basic (M34), `oauth2` moves its one flow under `flows` (M36), and `apiKey` and anything else are copied (M35).
    fn security_scheme(&mut self, scheme: &Value, from: &str, to: &str) -> Value {
        let Value::Object(object) = scheme else {
            return scheme.clone();
        };
        match object.get("type").and_then(Value::as_str) {
            Some("basic") => self.basic(object, from, to),
            Some("oauth2") => self.oauth2(object, from, to),
            _ => scheme.clone(),
        }
    }

    /// `type: basic` becomes `type: http` with `scheme: basic` right after it; `description` and `x-` keys stay in order.
    fn basic(&mut self, scheme: &Map<String, Value>, from: &str, to: &str) -> Value {
        let mut converted = Map::with_capacity(scheme.len() + 1);
        for (key, value) in scheme {
            match key.as_str() {
                "type" => {
                    converted.insert(key.clone(), Value::String("http".to_owned()));
                    converted.insert("scheme".to_owned(), Value::String("basic".to_owned()));
                    self.reverse.insert(
                        append_pointer(to, "scheme"),
                        append_pointer(from, "type"),
                        Mode::Ancestor,
                    );
                }
                // Not a Swagger 2.0 field, and the converter writes its own.
                "scheme" => {}
                _ => {
                    converted.insert(key.clone(), value.clone());
                }
            }
        }
        Value::Object(converted)
    }

    /// An oauth2 scheme's `flow` becomes the one entry of `flows` at its position, named as 3.0 names it, holding the scheme's URLs and `scopes` in their 2.0 order; a missing `scopes` becomes `{}`, and `x-` keys inside `scopes` are stripped, since 3.0 would read them as scope names (M40).
    ///
    /// Another `flow` string is kept as the flow's name for the parser to report; without a `flow` there is no flow to write.
    fn oauth2(&mut self, scheme: &Map<String, Value>, from: &str, to: &str) -> Value {
        let name = scheme
            .get("flow")
            .and_then(Value::as_str)
            .map(|flow| match flow {
                "application" => "clientCredentials",
                "accessCode" => "authorizationCode",
                // `implicit` and `password` keep their names.
                flow => flow,
            });
        let mut converted = Map::with_capacity(scheme.len());
        for (key, value) in scheme {
            match key.as_str() {
                "flow" => {
                    if let Some(name) = name {
                        let flows_to = append_pointer(to, "flows");
                        let mut flow_to = flows_to.clone();
                        push_pointer_token(&mut flow_to, name);
                        self.reverse.insert(flow_to, from.to_owned(), Mode::Prefix);
                        self.reverse
                            .insert(flows_to, append_pointer(from, "flow"), Mode::Ancestor);
                        let mut flows = Map::with_capacity(1);
                        flows.insert(name.to_owned(), flow(scheme));
                        converted.insert("flows".to_owned(), Value::Object(flows));
                    }
                }
                // Moved into the flow; `flows` is not a Swagger 2.0 field, and the converter writes its own.
                "authorizationUrl" | "tokenUrl" | "scopes" | "flows" => {}
                _ => {
                    converted.insert(key.clone(), value.clone());
                }
            }
        }
        Value::Object(converted)
    }
}

/// The OAuth Flow Object an oauth2 scheme's fields describe (`3.0.4#oauth-flow-object`).
fn flow(scheme: &Map<String, Value>) -> Value {
    let mut flow = Map::with_capacity(3);
    for (key, value) in scheme {
        match key.as_str() {
            "authorizationUrl" | "tokenUrl" => {
                flow.insert(key.clone(), value.clone());
            }
            "scopes" => {
                let scopes = match value {
                    Value::Object(scopes) => Value::Object(
                        scopes
                            .iter()
                            .filter(|(scope, _)| !scope.starts_with("x-"))
                            .map(|(scope, description)| (scope.clone(), description.clone()))
                            .collect(),
                    ),
                    // Not a map of scopes: left for the parser to report.
                    _ => value.clone(),
                };
                flow.insert(key.clone(), scopes);
            }
            _ => {}
        }
    }
    if !flow.contains_key("scopes") {
        flow.insert("scopes".to_owned(), Value::Object(Map::new()));
    }
    Value::Object(flow)
}

#[cfg(test)]
mod tests;
