//! Converts a Swagger 2.0 document into an OpenAPI 3.0.4 tree before the loader walks it, so every later stage reads it under the 3.0 rules.

pub(crate) mod pointer_map;
