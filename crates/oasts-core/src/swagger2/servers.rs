//! Swagger 2.0 `host`, `basePath` and `schemes` (`2.0#swaggerHost`, `2.0#swaggerBasePath`, `2.0#swaggerSchemes`, `2.0#operationSchemes`) become OpenAPI 3.0 Server Objects (`3.0.4#server-object`).

use serde_json::{Map, Value};

use super::Converter;

impl Converter<'_> {
    /// The root `servers` (M3, D5): one `scheme://host + basePath` per scheme in order, `//host + basePath` without schemes, and `basePath`, or `/` when it is empty, without a host.
    ///
    /// A value of the wrong type reads as absent; the caller writes `servers` only when one of the three keys is present, since an absent `servers` already means `/` (`3.0.4#oas-servers`).
    pub(crate) fn root_servers(&self) -> Value {
        let host = self.root.get("host").and_then(Value::as_str);
        server_objects(urls(host, self.base_path(), self.root.get("schemes")))
    }

    /// An operation's own `servers` from its `schemes` (M4): only with a root `host`, and only when they differ from the root's, which the operation would otherwise inherit.
    pub(crate) fn operation_servers(&self, operation: &Map<String, Value>) -> Option<Value> {
        let host = self.root.get("host").and_then(Value::as_str)?;
        let base = self.base_path();
        let own = urls(Some(host), base, operation.get("schemes"));
        (own != urls(Some(host), base, self.root.get("schemes"))).then(|| server_objects(own))
    }

    /// `basePath` without one trailing `/`, so `/` reads as empty and joins a host without doubling the slash.
    fn base_path(&self) -> &str {
        self.root
            .get("basePath")
            .and_then(Value::as_str)
            .map_or("", |path| path.strip_suffix('/').unwrap_or(path))
    }
}

fn urls(host: Option<&str>, base: &str, schemes: Option<&Value>) -> Vec<String> {
    let Some(host) = host else {
        let base = if base.is_empty() { "/" } else { base };
        return vec![base.to_owned()];
    };
    let schemes = schemes
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>();
    if schemes.is_empty() {
        return vec![format!("//{host}{base}")];
    }
    schemes
        .into_iter()
        .map(|scheme| format!("{scheme}://{host}{base}"))
        .collect()
}

fn server_objects(urls: Vec<String>) -> Value {
    Value::Array(
        urls.into_iter()
            .map(|url| {
                let mut server = Map::with_capacity(1);
                server.insert("url".to_owned(), Value::String(url));
                Value::Object(server)
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests;
