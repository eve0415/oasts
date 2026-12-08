//! Swagger 2.0 Parameter Objects (`2.0#parameter-object`): query, path and header parameters become OpenAPI 3.0 Parameter Objects, and body and formData parameters are set aside for the request body.

use std::borrow::Cow;
use std::collections::BTreeSet;

use serde_json::{Map, Value};

use super::pointer_map::Mode;
use super::references::missing_target;
use super::schema::FileFormat;
use super::{CODE_SWAGGER_COLLECTION_FORMAT, Converter};
use crate::diag::Severity;
use crate::loader::{
    append_pointer, append_pointer_index, push_pointer_token, unescape_pointer_token_borrowed,
};
use crate::parse::CODE_SHAPE;

/// Where a converted parameter is sent (`2.0#parameterIn`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Location {
    Query,
    Path,
    Header,
}

impl Location {
    const fn name(self) -> &'static str {
        match self {
            Self::Query => "query",
            Self::Path => "path",
            Self::Header => "header",
        }
    }

    /// The `style` and `explode` an array parameter here takes for `format`, or `None` when 3.0 has no style for it, since it defines the delimited styles for query parameters only.
    const fn style(self, format: CollectionFormat) -> Option<(&'static str, bool)> {
        match (self, format) {
            (Self::Query, format) => format.query_style(),
            (Self::Path | Self::Header, CollectionFormat::Csv) => Some(("simple", false)),
            (Self::Path | Self::Header, _) => None,
        }
    }

    const fn owner(self) -> CollectionOwner {
        match self {
            Self::Query => CollectionOwner::Query,
            Self::Path => CollectionOwner::Path,
            Self::Header => CollectionOwner::Header,
        }
    }
}

/// The two parameter locations that describe a request body rather than a 3.0 parameter.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BodyLocation {
    Body,
    FormData,
}

/// What a Parameter Object becomes in the 3.0 tree.
#[derive(Clone, Copy, Debug)]
enum Kind<'doc> {
    /// A query, path or header parameter, converted where it stands.
    Converted(Location, &'doc Map<String, Value>),
    /// A body or formData parameter, removed from its list for the request body.
    RequestBody(BodyLocation, &'doc Map<String, Value>),
    /// `type: file` outside formData, which 2.0 forbids (`2.0#parameterType`).
    File,
    /// An `in` that 2.0 does not define (`2.0#parameterIn`), such as 3.0's `cookie`, which the 3.0 parser would accept.
    InvalidLocation(&'doc Map<String, Value>),
    /// A value that is not an object, or a `$ref` the loader cannot follow: copied for the loader and parser to report.
    Unknown,
}

fn kind(parameter: &Value) -> Kind<'_> {
    let Value::Object(parameter) = parameter else {
        return Kind::Unknown;
    };
    let location = match parameter.get("in").and_then(Value::as_str) {
        Some("body") => return Kind::RequestBody(BodyLocation::Body, parameter),
        Some("formData") => return Kind::RequestBody(BodyLocation::FormData, parameter),
        Some("query") => Location::Query,
        Some("path") => Location::Path,
        Some("header") => Location::Header,
        _ if parameter.contains_key("$ref") => return Kind::Unknown,
        _ => return Kind::InvalidLocation(parameter),
    };
    if parameter.get("type").and_then(Value::as_str) == Some("file") {
        return Kind::File;
    }
    Kind::Converted(location, parameter)
}

/// A body or formData parameter taken out of a `parameters` list, for the request body built from it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RequestBodyParameter<'doc> {
    pub(crate) location: BodyLocation,
    /// The 2.0 Parameter Object, past any `$ref`.
    pub(crate) parameter: &'doc Map<String, Value>,
    /// The 2.0 pointer of the list element.
    pub(crate) pointer: String,
    /// The 2.0 pointer of the Parameter Object: the element itself, or the target its `$ref` names, such as `/parameters/X`.
    pub(crate) origin: String,
}

/// One converted `parameters` list.
#[derive(Debug)]
pub(crate) struct ParameterList<'doc> {
    /// The converted list, or `None` when every entry moved to the request body or was dropped.
    pub(crate) parameters: Option<Value>,
    /// The body and formData entries, in list order.
    pub(crate) request_body: Vec<RequestBodyParameter<'doc>>,
}

/// What one list element became.
enum Outcome<'doc> {
    Keep(Value),
    RequestBody(RequestBodyParameter<'doc>),
    Drop,
}

/// How an array parameter is serialized in 3.0.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Serialization {
    Style(&'static str, bool),
    /// The caller serializes the value, sent as a `text/plain` string (`3.0.4#parameter-content`).
    Content,
}

/// A `collectionFormat` value as read, with an invalid one read as the default `csv` (`2.0#parameterCollectionFormat`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CollectionFormat {
    Csv,
    Ssv,
    Tsv,
    Pipes,
    Multi,
}

impl CollectionFormat {
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Ssv => "ssv",
            Self::Tsv => "tsv",
            Self::Pipes => "pipes",
            Self::Multi => "multi",
        }
    }

    /// The `style` and `explode` a query parameter, or an urlencoded form field's Encoding Object, takes (`3.0.4#style-values`); `tsv` has none.
    pub(crate) const fn query_style(self) -> Option<(&'static str, bool)> {
        match self {
            Self::Csv => Some(("form", false)),
            Self::Multi => Some(("form", true)),
            Self::Ssv => Some(("spaceDelimited", false)),
            Self::Pipes => Some(("pipeDelimited", false)),
            Self::Tsv => None,
        }
    }
}

/// The object a `collectionFormat` belongs to, which decides the values it may take (`multi` only on query and formData parameters) and the message that names it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CollectionOwner {
    Query,
    FormData,
    Path,
    Header,
    Items,
    ResponseHeader,
}

impl CollectionOwner {
    const fn invalid_message(self) -> &'static str {
        match self {
            Self::Query | Self::FormData => {
                "parameter.collectionFormat must be csv, ssv, tsv, pipes, or multi"
            }
            Self::Path | Self::Header => {
                "parameter.collectionFormat must be csv, ssv, tsv, or pipes"
            }
            Self::Items => "items.collectionFormat must be csv, ssv, tsv, or pipes",
            Self::ResponseHeader => "header.collectionFormat must be csv, ssv, tsv, or pipes",
        }
    }
}

/// A key of a non-body parameter that moves into its 3.0 `schema` (M22), `x-nullable` included, since 3.0 reads nullability there.
pub(crate) fn moves_into_schema(key: &str) -> bool {
    matches!(
        key,
        "type"
            | "format"
            | "items"
            | "default"
            | "maximum"
            | "exclusiveMaximum"
            | "minimum"
            | "exclusiveMinimum"
            | "maxLength"
            | "minLength"
            | "pattern"
            | "maxItems"
            | "minItems"
            | "uniqueItems"
            | "enum"
            | "multipleOf"
            | "x-nullable"
    )
}

/// The Items Object chain with every nested `collectionFormat` removed, since a 3.0 Schema Object has no such keyword.
pub(super) fn without_collection_formats(items: &Value) -> Value {
    let Value::Object(items) = items else {
        return items.clone();
    };
    Value::Object(
        items
            .iter()
            .filter(|(key, _)| key.as_str() != "collectionFormat")
            .map(|(key, value)| {
                let value = if key == "items" {
                    without_collection_formats(value)
                } else {
                    value.clone()
                };
                (key.clone(), value)
            })
            .collect(),
    )
}

/// One of the operation fields of a 2.0 Path Item (`2.0#path-item-object`).
pub(crate) fn is_method(key: &str) -> bool {
    matches!(
        key,
        "get" | "put" | "post" | "delete" | "options" | "head" | "patch"
    )
}

impl<'doc> Converter<'doc> {
    /// Registers the references into converted query, path and header parameters, whose type keywords move into a `schema` (M22), before anything is walked, since any schema may refer to them.
    ///
    /// A keyword such as `/parameters/X/items` moves to `/components/parameters/X/schema/items`, or under `content/text~1plain/schema` for a parameter the caller serializes, and a list element's to its 3.0 index; `name`, `in`, `description`, `required`, a query parameter's `allowEmptyValue` and `x-` keys stay on the parameter.
    pub(crate) fn register_parameter_references(&mut self) {
        let root = self.root;
        if let Some(Value::Object(parameters)) = root.get("parameters") {
            for (name, entry) in parameters {
                let from = append_pointer("/parameters", name);
                let to = append_pointer("/components/parameters", name);
                self.register_parameter(entry, &from, &to);
            }
        }
        let Some(Value::Object(paths)) = root.get("paths") else {
            return;
        };
        for (template, item) in paths {
            let Value::Object(item) = item else {
                continue;
            };
            if template.starts_with("x-") {
                continue;
            }
            let item_pointer = append_pointer("/paths", template);
            let lists = item
                .iter()
                .filter(|(key, _)| key.as_str() == "parameters")
                .map(|(_, list)| (append_pointer(&item_pointer, "parameters"), list))
                .chain(item.iter().filter(|(key, _)| is_method(key)).filter_map(
                    |(method, operation)| {
                        let pointer = append_pointer(&item_pointer, method);
                        Some((
                            append_pointer(&pointer, "parameters"),
                            operation.get("parameters")?,
                        ))
                    },
                ))
                .collect::<Vec<_>>();
            for (pointer, list) in lists {
                let mut kept = 0;
                for (index, element) in list.as_array().into_iter().flatten().enumerate() {
                    self.register_parameter(
                        element,
                        &append_pointer_index(&pointer, index),
                        &append_pointer_index(&pointer, kept),
                    );
                    if self.stays_in_list(element) {
                        kept += 1;
                    }
                }
            }
        }
    }

    /// Registers the keys of one parameter written in place at the 2.0 pointer `from`, converted at `to`.
    fn register_parameter(&mut self, element: &Value, from: &str, to: &str) {
        let Kind::Converted(location, parameter) = kind(element) else {
            return;
        };
        let array = parameter.get("type").and_then(Value::as_str) == Some("array");
        let schema_to =
            if array && array_serialization(parameter, location) == Serialization::Content {
                let mut schema = append_pointer(to, "content");
                push_pointer_token(&mut schema, "text/plain");
                schema
            } else {
                to.to_owned()
            };
        for key in parameter.keys() {
            let image = if moves_into_schema(key) && key != "x-nullable" {
                append_pointer(&append_pointer(&schema_to, "schema"), key)
            } else if matches!(key.as_str(), "name" | "in" | "description" | "required")
                || (key == "allowEmptyValue" && location == Location::Query)
                || (key.starts_with("x-") && !matches!(key.as_str(), "x-nullable" | "x-example"))
            {
                append_pointer(to, key)
            } else {
                continue;
            };
            self.register_reference(append_pointer(from, key), image);
        }
    }

    /// Converts a `parameters` list at the 2.0 pointer `pointer`, which names the same list in the 3.0 tree.
    ///
    /// Elements that stay get one row each from their 3.0 index to their 2.0 index, because removing body, formData and invalid entries shifts the indices after them.
    pub(crate) fn parameter_list(
        &mut self,
        list: &'doc Value,
        pointer: &str,
    ) -> ParameterList<'doc> {
        let Value::Array(elements) = list else {
            return ParameterList {
                parameters: Some(list.clone()),
                request_body: Vec::new(),
            };
        };
        let mut kept = Vec::with_capacity(elements.len());
        let mut request_body = Vec::new();
        for (index, element) in elements.iter().enumerate() {
            let from = append_pointer_index(pointer, index);
            let to = append_pointer_index(pointer, kept.len());
            match self.parameter_element(element, &from, &to) {
                Outcome::Keep(converted) => {
                    self.forward.insert(from, Some(to));
                    kept.push(converted);
                }
                // Its image is the request body of the operation that keeps it, if one does.
                Outcome::RequestBody(parameter) => {
                    self.request_body_elements.push(from);
                    request_body.push(parameter);
                }
                Outcome::Drop => self.forward.insert(from, None),
            }
        }
        // A list emptied by removals is omitted; one written empty stays as written.
        let parameters = (!kept.is_empty() || elements.is_empty()).then(|| Value::Array(kept));
        ParameterList {
            parameters,
            request_body,
        }
    }

    /// Converts the root `parameters` map into `components.parameters` (M26), or `None` when every entry moved elsewhere.
    ///
    /// Root formData entries stay in their 2.0 shape, as the target a reference from another document resolves to (M28); body entries become request bodies.
    pub(crate) fn root_parameters(&mut self, parameters: &'doc Value) -> Option<Value> {
        let Value::Object(parameters) = parameters else {
            // Not a map of parameters: left for the parser to report.
            return Some(parameters.clone());
        };
        let mut converted = Map::with_capacity(parameters.len());
        let mut from = String::from("/parameters");
        let mut to = String::from("/components/parameters");
        for (name, entry) in parameters {
            let (from_length, to_length) = (from.len(), to.len());
            push_pointer_token(&mut from, name);
            push_pointer_token(&mut to, name);
            match self.within(from.clone(), |converter| {
                converter.parameter_element(entry, &from, &to)
            }) {
                Outcome::Keep(parameter) => {
                    converted.insert(name.clone(), parameter);
                    self.forward.insert(from.clone(), Some(to.clone()));
                }
                Outcome::RequestBody(parameter)
                    if parameter.location == BodyLocation::FormData && parameter.origin == from =>
                {
                    converted.insert(name.clone(), entry.clone());
                    self.forward.insert(from.clone(), Some(to.clone()));
                }
                // Written into `components.requestBodies` by the root request bodies.
                Outcome::RequestBody(parameter) if parameter.origin == from => {
                    let body = append_pointer("/components/requestBodies", name);
                    self.forward.insert(from.clone(), Some(body));
                }
                Outcome::RequestBody(parameter) => {
                    self.root_parameter_aliases
                        .push((from.clone(), parameter.origin));
                }
                Outcome::Drop => self.forward.insert(from.clone(), None),
            }
            from.truncate(from_length);
            to.truncate(to_length);
        }
        (!converted.is_empty() || parameters.is_empty()).then_some(Value::Object(converted))
    }

    /// Converts one parameter list element read at `from` and written, if it stays, at `to`.
    ///
    /// A `$ref` to a parameter the converter writes elsewhere keeps naming it; a `$ref` to any other parameter is replaced by a converted copy, since its target stays in 2.0 shape.
    fn parameter_element(&mut self, element: &'doc Value, from: &str, to: &str) -> Outcome<'doc> {
        let (target, parameter) = match self.resolve_parameter(element) {
            Ok(resolved) => resolved,
            // A chain through a reference to nothing names no parameter, and the reference, left in place, could resolve against the converted list to another one.
            Err(Unresolved::Missing(reference)) => {
                self.report_missing_target(reference);
                return Outcome::Drop;
            }
            Err(Unresolved::Other(written)) => return self.unresolved_element(written, from, to),
        };
        // A parameter the converter writes elsewhere is reported there; any other is reported once, where it is written.
        let reported = match &target {
            Some(target) if self.converted_site(&target.pointer) => None,
            Some(target) => Some(target.pointer.as_str()),
            None => Some(from),
        };
        let origin = reported.unwrap_or(from).to_owned();
        let converted = match (kind(parameter), &target) {
            (Kind::RequestBody(location, parameter), _) => {
                return Outcome::RequestBody(RequestBodyParameter {
                    location,
                    parameter,
                    pointer: from.to_owned(),
                    origin: target
                        .as_ref()
                        .map_or_else(|| from.to_owned(), |target| target.pointer.clone()),
                });
            }
            (Kind::File, _) => {
                if let Some(pointer) = reported {
                    self.push_swagger_diagnostic(
                        CODE_SHAPE,
                        Severity::Error,
                        "parameter.type 'file' is allowed only on formData parameters; the parameter is ignored".to_owned(),
                        &append_pointer(pointer, "type"),
                    );
                }
                return Outcome::Drop;
            }
            (Kind::InvalidLocation(parameter), _) => {
                if let Some(pointer) = reported {
                    // A missing `in` has no node of its own, so the parameter carries the report.
                    let at = if parameter.contains_key("in") {
                        append_pointer(pointer, "in")
                    } else {
                        pointer.to_owned()
                    };
                    self.push_swagger_diagnostic(
                        CODE_SHAPE,
                        Severity::Error,
                        "parameter.in must be query, header, path, formData, or body; the parameter is ignored".to_owned(),
                        &at,
                    );
                }
                return Outcome::Drop;
            }
            (Kind::Converted(location, parameter), Some(target))
                if !self.converted_site(&target.pointer) =>
            {
                self.convert_parameter(parameter, location, &target.pointer, to)
            }
            (Kind::Converted(..) | Kind::Unknown, Some(target)) => self.reference_element(target),
            (Kind::Converted(location, parameter), None) => {
                self.convert_parameter(parameter, location, from, to)
            }
            (Kind::Unknown, None) => parameter.clone(),
        };
        self.reverse.insert(to.to_owned(), origin, Mode::Prefix);
        Outcome::Keep(converted)
    }

    /// Keeps an element whose chain the converter cannot resolve within this document, from `written`, the element's own `$ref`: a reference to another document, a cycle, or a fragment that is no JSON Pointer.
    ///
    /// A chain that fails past its first hop keeps that hop, naming where its target now stands, so the target reports its own failure and a cycle stays a cycle; otherwise the element keeps the reference the user wrote, for the loader to follow or report.
    /// Nothing beside `$ref` is kept, since a 2.0 reference stands for its target alone and the loader would otherwise follow the references beside it.
    fn unresolved_element(&mut self, written: &'doc str, from: &str, to: &str) -> Outcome<'doc> {
        self.reverse
            .insert(to.to_owned(), from.to_owned(), Mode::Prefix);
        Outcome::Keep(
            self.first_hop(written)
                .unwrap_or_else(|| reference_object(written.to_owned())),
        )
    }

    /// The parameter an element describes, past every same-document `$ref`, with the last reference and the escaped 2.0 pointer it names when there was one.
    fn resolve_parameter(
        &self,
        element: &'doc Value,
    ) -> Result<(Option<ParameterTarget<'doc>>, &'doc Value), Unresolved<'doc>> {
        let mut parameter = element;
        let mut target = None;
        let mut seen = BTreeSet::new();
        let mut own = None;
        while let Some(Value::String(reference)) = parameter.get("$ref") {
            let written = *own.get_or_insert(reference.as_str());
            let Some((pointer, next)) = self.local_reference(reference) else {
                return Err(if missing_target(self.root, reference).is_some() {
                    Unresolved::Missing(reference)
                } else {
                    Unresolved::Other(written)
                });
            };
            if !seen.insert(pointer.clone()) {
                return Err(Unresolved::Other(written));
            }
            parameter = next;
            target = Some(ParameterTarget { pointer, reference });
        }
        Ok((target, parameter))
    }

    /// A Reference Object naming the target of an element's own `$ref` where the 3.0 tree holds it, or `None` when it names nothing in this document.
    fn first_hop(&self, reference: &'doc str) -> Option<Value> {
        let (pointer, _) = self.local_reference(reference)?;
        Some(self.reference_element(&ParameterTarget { pointer, reference }))
    }

    /// Whether the converter writes the parameter at the 2.0 pointer `target` in a place of its own: a root parameter, or an element of a converted `parameters` list.
    fn converted_site(&self, target: &str) -> bool {
        let tokens = decoded_tokens(target);
        let tokens = tokens.iter().map(AsRef::as_ref).collect::<Vec<&str>>();
        match tokens.as_slice() {
            ["parameters", _] => self.root.get("parameters").is_some_and(Value::is_object),
            ["paths", template, rest @ ..] if !template.starts_with("x-") => {
                let item = self
                    .root
                    .get("paths")
                    .and_then(|paths| paths.get(*template));
                let list = match rest {
                    ["parameters", _] => item.and_then(|item| item.get("parameters")),
                    [method, "parameters", _] if is_method(method) => item
                        .and_then(|item| item.get(*method))
                        .and_then(|operation| operation.get("parameters")),
                    _ => None,
                };
                list.is_some_and(Value::is_array)
            }
            _ => false,
        }
    }

    /// The body and formData entries of a `parameters` list at the 2.0 pointer `pointer`, in list order, read without converting anything.
    pub(crate) fn request_body_entries(
        &self,
        list: &'doc Value,
        pointer: &str,
    ) -> Vec<RequestBodyParameter<'doc>> {
        list.as_array()
            .into_iter()
            .flatten()
            .enumerate()
            .filter_map(|(index, element)| {
                let (target, parameter) = self.resolve_parameter(element).ok()?;
                let Kind::RequestBody(location, parameter) = kind(parameter) else {
                    return None;
                };
                let pointer = append_pointer_index(pointer, index);
                Some(RequestBodyParameter {
                    location,
                    parameter,
                    origin: target.map_or_else(|| pointer.clone(), |target| target.pointer),
                    pointer,
                })
            })
            .collect()
    }

    /// Whether an element stays in its converted list, which decides the 3.0 index of every element after it.
    fn stays_in_list(&self, element: &'doc Value) -> bool {
        match self.resolve_parameter(element) {
            Ok((_, parameter)) => matches!(kind(parameter), Kind::Converted(..) | Kind::Unknown),
            Err(Unresolved::Missing(_)) => false,
            Err(Unresolved::Other(_)) => true,
        }
    }

    /// A Reference Object naming the parameter its chain of `$ref`s ends at, where the 3.0 tree holds it: a chain through other nodes is shortened to its last reference, which the converted tree still resolves, and nothing beside `$ref` is kept, since a 2.0 reference has no other field.
    fn reference_element(&self, target: &ParameterTarget<'_>) -> Value {
        let rewritten = self
            .parameter_reference(target.reference, &target.pointer)
            .unwrap_or_else(|| target.reference.to_owned());
        reference_object(rewritten)
    }

    /// The rewritten form of a parameter reference whose target stays a parameter, or `None` when its target did not move.
    ///
    /// `#/parameters/X` becomes `#/components/parameters/X`; a reference into a converted `parameters` list follows the element to its 3.0 index.
    /// Only the reference itself is rewritten: a reference to a node inside a parameter stays as written, since the parameter's keywords moved into its `schema`.
    fn parameter_reference(&self, reference: &str, target: &str) -> Option<String> {
        let tokens = decoded_tokens(target);
        let tokens = tokens.iter().map(AsRef::as_ref).collect::<Vec<&str>>();
        let (list, index) = match tokens.as_slice() {
            ["parameters", _] => {
                // The raw name token is kept as written, unless decoding split the raw tokens, as `%2F` does.
                return Some(
                    reference
                        .strip_prefix("#/")
                        .and_then(|tokens| tokens.split_once('/'))
                        .map_or_else(
                            || format!("#/components{}", target.replace('%', "%25")),
                            |(_, name)| format!("#/components/parameters/{name}"),
                        ),
                );
            }
            ["paths", template, rest @ ..] if !template.starts_with("x-") => {
                let path_item = self.root.get("paths")?.get(*template)?;
                match rest {
                    ["parameters", index] => (path_item.get("parameters")?, *index),
                    [method, "parameters", index] if is_method(method) => {
                        (path_item.get(*method)?.get("parameters")?, *index)
                    }
                    _ => return None,
                }
            }
            _ => return None,
        };
        let position = index.parse::<usize>().ok()?;
        let kept = list
            .as_array()?
            .get(..position)?
            .iter()
            .filter(|element| self.stays_in_list(element))
            .count();
        // Rebuilt from the decoded pointer, since a raw token may hide a `/` behind `%2F`; a literal `%` is encoded again so the loader decodes back to the same pointer.
        let (head, _) = target.rsplit_once('/')?;
        (kept != position).then(|| format!("#{}/{kept}", head.replace('%', "%25")))
    }

    /// The body and formData parameters of an operation in merged order: the path item's, less those the operation redeclares by `(name, in)`, then the operation's own (`2.0#pathItemParameters`), as the parser's `merge_parameters` orders them.
    pub(crate) fn merged_request_body(
        &self,
        path_request_body: &[RequestBodyParameter<'doc>],
        operation_parameters: Option<&'doc Value>,
        own_request_body: Vec<RequestBodyParameter<'doc>>,
    ) -> Vec<RequestBodyParameter<'doc>> {
        let redeclared = operation_parameters
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|element| self.resolve_parameter(element).ok())
            .filter_map(|(_, parameter)| parameter.as_object().and_then(identity))
            .collect::<BTreeSet<_>>();
        let mut merged = path_request_body
            .iter()
            .filter(|parameter| {
                identity(parameter.parameter).is_none_or(|key| !redeclared.contains(&key))
            })
            .cloned()
            .collect::<Vec<_>>();
        merged.extend(own_request_body);
        merged
    }

    /// Converts a query, path or header Parameter Object read at `from` into the 3.0 parameter written at `to`.
    ///
    /// The type keywords move into `schema` at the position of `type` (or of the first moved keyword when `type` is missing), `x-example` becomes `example` where it stands, and an array's `style` and `explode` stand where `collectionFormat` did, or last when it is absent.
    fn convert_parameter(
        &mut self,
        parameter: &Map<String, Value>,
        location: Location,
        from: &str,
        to: &str,
    ) -> Value {
        let serialization = if parameter.get("type").and_then(Value::as_str) == Some("array") {
            Some(self.serialization(parameter, location, from))
        } else {
            self.check_unused_collection_formats(parameter, from, location.owner());
            None
        };
        let schema_to = if serialization == Some(Serialization::Content) {
            let content = append_pointer(to, "content");
            self.reverse
                .insert(content.clone(), from.to_owned(), Mode::Ancestor);
            let mut schema = append_pointer(&content, "text/plain");
            push_pointer_token(&mut schema, "schema");
            schema
        } else {
            append_pointer(to, "schema")
        };
        self.reverse
            .insert(schema_to.clone(), from.to_owned(), Mode::Prefix);
        let schema = self.parameter_schema(parameter, from, &schema_to, FileFormat::Binary);
        let mut schema = Some(match serialization {
            Some(Serialization::Content) => {
                let mut media = Map::with_capacity(1);
                media.insert("schema".to_owned(), schema);
                let mut content = Map::with_capacity(1);
                content.insert("text/plain".to_owned(), Value::Object(media));
                ("content", Value::Object(content))
            }
            Some(Serialization::Style(..)) | None => ("schema", schema),
        });
        let mut style = match serialization {
            Some(Serialization::Style(style, explode)) => {
                let origin = if parameter.contains_key("collectionFormat") {
                    append_pointer(from, "collectionFormat")
                } else {
                    from.to_owned()
                };
                for key in ["style", "explode"] {
                    self.reverse
                        .insert(append_pointer(to, key), origin.clone(), Mode::Ancestor);
                }
                Some((style, explode))
            }
            Some(Serialization::Content) | None => None,
        };
        let anchor = if parameter.contains_key("type") {
            Some("type")
        } else {
            parameter
                .keys()
                .map(String::as_str)
                .find(|key| moves_into_schema(key))
        };
        let mut converted = Map::with_capacity(parameter.len() + 2);
        for (key, value) in parameter {
            match key.as_str() {
                key if Some(key) == anchor => {
                    converted.extend(
                        schema
                            .take()
                            .map(|(name, schema)| (name.to_owned(), schema)),
                    );
                }
                "collectionFormat" => {
                    if let Some((style, explode)) = style.take() {
                        insert_style(&mut converted, style, explode);
                    }
                }
                key if moves_into_schema(key) => {}
                "allowEmptyValue" => {
                    if location == Location::Query {
                        converted.insert(key.to_owned(), value.clone());
                    }
                }
                "x-example" => {
                    converted.insert("example".to_owned(), value.clone());
                    self.reverse.insert(
                        append_pointer(to, "example"),
                        append_pointer(from, "x-example"),
                        Mode::Ancestor,
                    );
                }
                // Not Swagger 2.0 Parameter fields: the converter writes its own `schema`, `content`, `style`, `explode` and `example`, and the 3.0-only `allowReserved` would change how the value is encoded.
                "schema" | "content" | "style" | "explode" | "example" | "allowReserved"
                | "deprecated" | "examples" => {}
                _ => {
                    converted.insert(key.to_owned(), value.clone());
                }
            }
        }
        if let Some((style, explode)) = style {
            insert_style(&mut converted, style, explode);
        }
        Value::Object(converted)
    }

    /// The Schema Object a non-body parameter's type keywords describe (M22), read at the parameter's 2.0 pointer `from` and written at `to`: Items Objects become schemas with their `x-` keys (M24), `x-nullable` becomes `nullable` (M38), and nested `collectionFormat` keys are removed.
    pub(crate) fn parameter_schema(
        &mut self,
        parameter: &Map<String, Value>,
        from: &str,
        to: &str,
        file: FileFormat,
    ) -> Value {
        let source = parameter
            .iter()
            .filter(|(key, _)| moves_into_schema(key))
            .map(|(key, value)| {
                let value = if key == "items" {
                    without_collection_formats(value)
                } else {
                    value.clone()
                };
                (key.clone(), value)
            })
            .collect::<Map<_, _>>();
        self.schema(&Value::Object(source), from, to, file)
    }

    /// How an array parameter is serialized (M13-M15, M18), reporting an invalid `collectionFormat` (M19) and one 3.0 cannot express.
    fn serialization(
        &mut self,
        parameter: &Map<String, Value>,
        location: Location,
        from: &str,
    ) -> Serialization {
        let format = self.collection_format(parameter, from, location.owner());
        let nested = self
            .nested_collection_format(parameter, from)
            .map(|(pointer, _)| pointer);
        let style = location.style(format);
        let name = parameter
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if style.is_none() {
            self.push_swagger_diagnostic(
                CODE_SWAGGER_COLLECTION_FORMAT,
                Severity::Warning,
                format!(
                    "parameter '{name}' uses collectionFormat '{}', which OpenAPI 3.0 cannot express on a {} parameter; it becomes a string the caller serializes",
                    format.name(),
                    location.name()
                ),
                &append_pointer(from, "collectionFormat"),
            );
        }
        if let Some(pointer) = &nested {
            self.push_swagger_diagnostic(
                CODE_SWAGGER_COLLECTION_FORMAT,
                Severity::Warning,
                format!(
                    "parameter '{name}' nests a collectionFormat inside items, which OpenAPI 3.0 cannot express; it becomes a string the caller serializes"
                ),
                pointer,
            );
        }
        array_serialization(parameter, location)
    }

    /// Reads the `collectionFormat` of `owner_object`, the 2.0 object at `owner_pointer`, reporting a value its owner may not take (M19) and reading it as `csv`, so conversion goes on.
    pub(crate) fn collection_format(
        &mut self,
        owner_object: &Map<String, Value>,
        owner_pointer: &str,
        owner: CollectionOwner,
    ) -> CollectionFormat {
        written_collection_format(owner_object, owner).unwrap_or_else(|| {
            self.push_swagger_diagnostic(
                CODE_SHAPE,
                Severity::Error,
                owner.invalid_message().to_owned(),
                &append_pointer(owner_pointer, "collectionFormat"),
            );
            CollectionFormat::Csv
        })
    }

    /// The 2.0 pointer and value of the first `collectionFormat` an array Items Object nested in `parameter` declares (M18), after checking every nested value; one on an Items Object that is not an array means nothing and is dropped, as on a parameter (M20), once checked.
    pub(crate) fn nested_collection_format(
        &mut self,
        parameter: &Map<String, Value>,
        from: &str,
    ) -> Option<(String, CollectionFormat)> {
        let mut first = None;
        let mut pointer = append_pointer(from, "items");
        let mut level = parameter.get("items");
        while let Some(Value::Object(items)) = level {
            if items.contains_key("collectionFormat") {
                let format = self.collection_format(items, &pointer, CollectionOwner::Items);
                if items.get("type").and_then(Value::as_str) == Some("array") {
                    first.get_or_insert_with(|| {
                        (append_pointer(&pointer, "collectionFormat"), format)
                    });
                }
            }
            push_pointer_token(&mut pointer, "items");
            level = items.get("items");
        }
        first
    }

    /// Checks the `collectionFormat` of an object that is not an array and of its Items Objects: the value means nothing there (M20), so it is dropped, but one its owner may not take is still invalid 2.0 (M19).
    pub(crate) fn check_unused_collection_formats(
        &mut self,
        object: &Map<String, Value>,
        pointer: &str,
        owner: CollectionOwner,
    ) {
        if object.contains_key("collectionFormat") {
            self.collection_format(object, pointer, owner);
        }
        self.nested_collection_format(object, pointer);
    }
}

/// The `collectionFormat` an object declares, `csv` when it declares none, or `None` for a value its owner may not take (M19).
pub(super) fn written_collection_format(
    owner_object: &Map<String, Value>,
    owner: CollectionOwner,
) -> Option<CollectionFormat> {
    let Some(value) = owner_object.get("collectionFormat") else {
        return Some(CollectionFormat::Csv);
    };
    match value.as_str() {
        Some("csv") => Some(CollectionFormat::Csv),
        Some("ssv") => Some(CollectionFormat::Ssv),
        Some("tsv") => Some(CollectionFormat::Tsv),
        Some("pipes") => Some(CollectionFormat::Pipes),
        Some("multi") if matches!(owner, CollectionOwner::Query | CollectionOwner::FormData) => {
            Some(CollectionFormat::Multi)
        }
        _ => None,
    }
}

/// How an array parameter is serialized (M13-M15, M18), decided without reporting anything, so that what references are registered against and what the conversion writes agree: an invalid `collectionFormat` reads as `csv`, and one nested in array items makes the parameter a string the caller serializes.
fn array_serialization(parameter: &Map<String, Value>, location: Location) -> Serialization {
    let format =
        written_collection_format(parameter, location.owner()).unwrap_or(CollectionFormat::Csv);
    match location.style(format) {
        Some((style, explode)) if !nests_collection_format(parameter) => {
            Serialization::Style(style, explode)
        }
        _ => Serialization::Content,
    }
}

/// Whether an array Items Object nested in `object` declares a `collectionFormat` (M18), which makes the value a string the caller serializes.
pub(super) fn nests_collection_format(object: &Map<String, Value>) -> bool {
    let mut level = object.get("items");
    while let Some(Value::Object(items)) = level {
        if items.contains_key("collectionFormat")
            && items.get("type").and_then(Value::as_str) == Some("array")
        {
            return true;
        }
        level = items.get("items");
    }
    false
}

/// The keys of a parameter or header whose image moves into its 3.0 `schema`, for references into them: `x-nullable` becomes `nullable`, so nothing stands at its own name.
pub(super) fn schema_keywords(object: &Map<String, Value>) -> impl Iterator<Item = &String> {
    object
        .keys()
        .filter(|key| moves_into_schema(key) && key.as_str() != "x-nullable")
}

/// Why a parameter list element's `$ref` chain names no parameter.
#[derive(Debug)]
enum Unresolved<'doc> {
    /// A reference, as written, whose target the 2.0 document lacks.
    Missing(&'doc str),
    /// A reference cycle, or a reference that is not a JSON Pointer into this document, with the element's own `$ref` as written.
    Other(&'doc str),
}

/// The node a parameter list element's `$ref` chain ends at.
#[derive(Debug)]
struct ParameterTarget<'doc> {
    /// The escaped, percent-decoded 2.0 pointer of the target.
    pointer: String,
    /// The last `$ref` of the chain, as written.
    reference: &'doc str,
}

/// A Reference Object holding only `$ref`.
pub(super) fn reference_object(reference: String) -> Value {
    let mut object = Map::with_capacity(1);
    object.insert("$ref".to_owned(), Value::String(reference));
    Value::Object(object)
}

/// The unescaped tokens of a pointer that resolved already, so every token unescapes.
pub(super) fn decoded_tokens(pointer: &str) -> Vec<Cow<'_, str>> {
    pointer
        .strip_prefix('/')
        .into_iter()
        .flat_map(|tokens| tokens.split('/'))
        .map(|token| unescape_pointer_token_borrowed(token).unwrap_or(Cow::Borrowed(token)))
        .collect()
}

/// The `(name, in)` pair that identifies a parameter for the path-level merge (`2.0#pathItemParameters`).
fn identity(parameter: &Map<String, Value>) -> Option<(&str, &str)> {
    Some((
        parameter.get("name")?.as_str()?,
        parameter.get("in")?.as_str()?,
    ))
}

fn insert_style(converted: &mut Map<String, Value>, style: &str, explode: bool) {
    converted.insert("style".to_owned(), Value::String(style.to_owned()));
    converted.insert("explode".to_owned(), Value::Bool(explode));
}

#[cfg(test)]
mod tests {
    use serde_json::{Map, Value, json};

    use super::{BodyLocation, CollectionFormat, CollectionOwner};
    use crate::diag::Severity;
    use crate::swagger2::tests::converted;
    use crate::swagger2::{Conversion, Converter};

    const SOURCE: &str = "workspace/openapi.yaml";
    const LIST: &str = "/paths/~1p/get/parameters";

    /// Converts a document whose one operation, `GET /p`, declares `parameters`.
    fn operation(parameters: Value) -> Conversion {
        converted(json!({
            "swagger": "2.0",
            "paths": { "/p": { "get": {
                "parameters": parameters,
                "responses": { "200": { "description": "ok" } }
            } } }
        }))
    }

    fn text(value: &Value) -> String {
        serde_json::to_string(value).expect("serializes")
    }

    fn listed(conversion: &Conversion) -> String {
        text(&conversion.value["paths"]["/p"]["get"]["parameters"])
    }

    fn diagnostics(conversion: &Conversion) -> Vec<(&str, Severity, &str, &str, &str)> {
        conversion
            .diagnostics
            .iter()
            .map(|diagnostic| {
                (
                    diagnostic.code,
                    diagnostic.severity,
                    diagnostic.message.as_str(),
                    diagnostic.source_id.as_deref().unwrap_or_default(),
                    diagnostic.json_pointer.as_deref().unwrap_or_default(),
                )
            })
            .collect()
    }

    fn object(value: &Value) -> &Map<String, Value> {
        value.as_object().expect("a test value is an object")
    }

    #[test]
    fn type_keywords_move_into_schema_at_the_position_of_type() {
        let conversion = operation(json!([
            {
                "name": "limit", "in": "query", "description": "page size", "format": "int32", "x-a": 1,
                "type": "integer", "required": true, "default": 10, "maximum": 100, "exclusiveMaximum": true,
                "minimum": 1, "exclusiveMinimum": false, "multipleOf": 1, "enum": [10, 20], "x-b": 2
            },
            { "name": "X-Tag", "in": "header", "type": "string", "maxLength": 5, "minLength": 1, "pattern": "^[a-z]+$" },
            {
                "name": "ids", "in": "query", "type": "array", "maxItems": 3, "minItems": 1, "uniqueItems": true,
                "items": { "type": "integer", "x-unit": "id", "minimum": 0 }
            }
        ]));

        assert_eq!(
            listed(&conversion),
            concat!(
                r#"[{"name":"limit","in":"query","description":"page size","x-a":1,"#,
                r#""schema":{"format":"int32","type":"integer","default":10,"maximum":100,"exclusiveMaximum":true,"minimum":1,"exclusiveMinimum":false,"multipleOf":1,"enum":[10,20]},"#,
                r#""required":true,"x-b":2},"#,
                r#"{"name":"X-Tag","in":"header","schema":{"type":"string","maxLength":5,"minLength":1,"pattern":"^[a-z]+$"}},"#,
                r#"{"name":"ids","in":"query","schema":{"type":"array","maxItems":3,"minItems":1,"uniqueItems":true,"items":{"type":"integer","x-unit":"id","minimum":0}},"style":"form","explode":false}]"#
            )
        );
        let origin = |pointer: &str| conversion.reverse.origin(pointer).into_owned();
        assert_eq!(
            origin("/paths/~1p/get/parameters/0/schema/maximum"),
            "/paths/~1p/get/parameters/0/maximum"
        );
        assert_eq!(
            origin("/paths/~1p/get/parameters/2/schema/items/x-unit"),
            "/paths/~1p/get/parameters/2/items/x-unit"
        );
        assert_eq!(
            origin("/paths/~1p/get/parameters/2/style"),
            "/paths/~1p/get/parameters/2"
        );
        assert_eq!(
            origin("/paths/~1p/get/parameters/2/explode"),
            "/paths/~1p/get/parameters/2"
        );
        assert!(conversion.diagnostics.is_empty());
    }

    #[test]
    fn without_type_the_schema_takes_the_position_of_the_first_moved_keyword() {
        let conversion = operation(json!([
            { "name": "q", "in": "query", "description": "d", "format": "date", "x-c": 1, "maxLength": 3 },
            { "name": "r", "in": "query", "description": "nothing to move" }
        ]));

        assert_eq!(
            listed(&conversion),
            concat!(
                r#"[{"name":"q","in":"query","description":"d","schema":{"format":"date","maxLength":3},"x-c":1},"#,
                r#"{"name":"r","in":"query","description":"nothing to move"}]"#
            )
        );
    }

    #[test]
    fn an_array_without_items_gets_any_items() {
        let conversion = operation(json!([{ "name": "a", "in": "query", "type": "array" }]));

        assert_eq!(
            listed(&conversion),
            r#"[{"name":"a","in":"query","schema":{"type":"array","items":{}},"style":"form","explode":false}]"#
        );
        assert_eq!(
            conversion
                .reverse
                .origin("/paths/~1p/get/parameters/0/schema/items"),
            "/paths/~1p/get/parameters/0"
        );
    }

    #[test]
    fn x_nullable_on_a_parameter_becomes_schema_nullable() {
        let conversion = operation(json!([
            { "name": "n", "in": "query", "type": "string", "x-nullable": true, "x-keep": 1 },
            { "name": "m", "in": "query", "x-nullable": false, "type": "string" }
        ]));

        assert_eq!(
            listed(&conversion),
            concat!(
                r#"[{"name":"n","in":"query","schema":{"type":"string","nullable":true},"x-keep":1},"#,
                r#"{"name":"m","in":"query","schema":{"type":"string"}}]"#
            )
        );
        assert_eq!(
            conversion
                .reverse
                .origin("/paths/~1p/get/parameters/0/schema/nullable"),
            "/paths/~1p/get/parameters/0/x-nullable"
        );
    }

    #[test]
    fn x_example_becomes_example_where_it_stands_and_keys_the_converter_writes_are_replaced() {
        let conversion = operation(json!([{
            "name": "e", "in": "query", "x-example": "abc", "type": "string", "example": "dropped",
            "schema": { "type": "integer" }, "content": {}, "style": "matrix", "explode": true
        }]));

        assert_eq!(
            listed(&conversion),
            r#"[{"name":"e","in":"query","example":"abc","schema":{"type":"string"}}]"#
        );
        assert_eq!(
            conversion
                .reverse
                .origin("/paths/~1p/get/parameters/0/example"),
            "/paths/~1p/get/parameters/0/x-example"
        );
    }

    #[test]
    fn fields_only_openapi_3_0_defines_are_dropped_from_a_parameter() {
        let conversion = operation(json!([{
            "name": "q", "in": "query", "type": "string", "allowReserved": true,
            "deprecated": true, "examples": { "a": { "value": "b" } }, "x-kept": 1
        }]));

        assert_eq!(
            listed(&conversion),
            r#"[{"name":"q","in":"query","schema":{"type":"string"},"x-kept":1}]"#
        );
        assert!(conversion.diagnostics.is_empty());
    }

    #[test]
    fn allow_empty_value_is_kept_on_query_parameters_only() {
        let conversion = operation(json!([
            { "name": "q", "in": "query", "type": "string", "allowEmptyValue": true },
            { "name": "p", "in": "path", "required": true, "type": "string", "allowEmptyValue": true },
            { "name": "h", "in": "header", "type": "string", "allowEmptyValue": true }
        ]));

        assert_eq!(
            listed(&conversion),
            concat!(
                r#"[{"name":"q","in":"query","schema":{"type":"string"},"allowEmptyValue":true},"#,
                r#"{"name":"p","in":"path","required":true,"schema":{"type":"string"}},"#,
                r#"{"name":"h","in":"header","schema":{"type":"string"}}]"#
            )
        );
    }

    /// The expected text of the array parameter `v` that [`matrix_parameter`] describes.
    fn styled(location: &str, style: &str, explode: bool, at_collection_format: bool) -> String {
        let schema = r#""schema":{"type":"array","items":{"type":"string"}}"#;
        let style = format!(r#""style":"{style}","explode":{explode}"#);
        if at_collection_format {
            format!(r#"{{"name":"v","in":"{location}",{schema},{style},"x-z":1}}"#)
        } else {
            format!(r#"{{"name":"v","in":"{location}",{schema},"x-z":1,{style}}}"#)
        }
    }

    fn serialized_by_caller(location: &str) -> String {
        format!(
            r#"{{"name":"v","in":"{location}","content":{{"text/plain":{{"schema":{{"type":"array","items":{{"type":"string"}}}}}}}},"x-z":1}}"#
        )
    }

    fn matrix_parameter(location: &str, format: Option<&str>) -> Value {
        let mut parameter =
            json!({ "name": "v", "in": location, "type": "array", "items": { "type": "string" } });
        if let Some(format) = format {
            parameter["collectionFormat"] = json!(format);
        }
        parameter["x-z"] = json!(1);
        parameter
    }

    /// Runs one cell of the collectionFormat matrix: the converted parameter's text and its diagnostics as `(code, severity, message)` at `/paths/~1p/get/parameters/0/collectionFormat`.
    fn cell(location: &str, format: Option<&str>) -> (String, Vec<(String, Severity, String)>) {
        let conversion = operation(json!([matrix_parameter(location, format)]));
        let diagnostics = diagnostics(&conversion)
            .into_iter()
            .map(|(code, severity, message, source, pointer)| {
                assert_eq!(
                    (source, pointer),
                    (SOURCE, "/paths/~1p/get/parameters/0/collectionFormat")
                );
                (code.to_owned(), severity, message.to_owned())
            })
            .collect();
        (
            text(&conversion.value["paths"]["/p"]["get"]["parameters"][0]),
            diagnostics,
        )
    }

    fn unexpressed(location: &str, format: &str) -> Vec<(String, Severity, String)> {
        vec![(
            "OASTS2311".to_owned(),
            Severity::Warning,
            format!(
                "parameter 'v' uses collectionFormat '{format}', which OpenAPI 3.0 cannot express on a {location} parameter; it becomes a string the caller serializes"
            ),
        )]
    }

    fn invalid(message: &str) -> Vec<(String, Severity, String)> {
        vec![("OASTS2102".to_owned(), Severity::Error, message.to_owned())]
    }

    #[test]
    fn query_collection_formats_map_to_style_and_explode() {
        let query_invalid = "parameter.collectionFormat must be csv, ssv, tsv, pipes, or multi";
        let cases = [
            (
                Some("csv"),
                styled("query", "form", false, true),
                Vec::new(),
            ),
            (None, styled("query", "form", false, false), Vec::new()),
            (
                Some("multi"),
                styled("query", "form", true, true),
                Vec::new(),
            ),
            (
                Some("ssv"),
                styled("query", "spaceDelimited", false, true),
                Vec::new(),
            ),
            (
                Some("pipes"),
                styled("query", "pipeDelimited", false, true),
                Vec::new(),
            ),
            (
                Some("tsv"),
                serialized_by_caller("query"),
                unexpressed("query", "tsv"),
            ),
            (
                Some("pipe"),
                styled("query", "form", false, true),
                invalid(query_invalid),
            ),
        ];

        for (format, parameter, diagnostics) in cases {
            assert_eq!(
                cell("query", format),
                (parameter, diagnostics),
                "{format:?}"
            );
        }
    }

    #[test]
    fn path_and_header_collection_formats_map_to_simple_or_a_caller_serialized_string() {
        let invalid_message = "parameter.collectionFormat must be csv, ssv, tsv, or pipes";
        for location in ["path", "header"] {
            let cases = [
                (
                    Some("csv"),
                    styled(location, "simple", false, true),
                    Vec::new(),
                ),
                (None, styled(location, "simple", false, false), Vec::new()),
                (
                    Some("multi"),
                    styled(location, "simple", false, true),
                    invalid(invalid_message),
                ),
                (
                    Some("ssv"),
                    serialized_by_caller(location),
                    unexpressed(location, "ssv"),
                ),
                (
                    Some("pipes"),
                    serialized_by_caller(location),
                    unexpressed(location, "pipes"),
                ),
                (
                    Some("tsv"),
                    serialized_by_caller(location),
                    unexpressed(location, "tsv"),
                ),
                (
                    Some("pipe"),
                    styled(location, "simple", false, true),
                    invalid(invalid_message),
                ),
            ];

            for (format, parameter, diagnostics) in cases {
                assert_eq!(
                    cell(location, format),
                    (parameter, diagnostics),
                    "{location} {format:?}"
                );
            }
        }
    }

    #[test]
    fn a_collection_format_that_is_not_a_string_is_invalid() {
        let conversion = operation(
            json!([{ "name": "v", "in": "query", "type": "array", "collectionFormat": 1 }]),
        );

        assert_eq!(
            diagnostics(&conversion),
            vec![(
                "OASTS2102",
                Severity::Error,
                "parameter.collectionFormat must be csv, ssv, tsv, pipes, or multi",
                SOURCE,
                "/paths/~1p/get/parameters/0/collectionFormat"
            )]
        );
    }

    #[test]
    fn caller_serialized_parameters_map_their_content_back_to_the_parameter() {
        let conversion = operation(
            json!([{ "name": "v", "in": "header", "type": "array", "items": { "type": "string" }, "collectionFormat": "tsv" }]),
        );
        let origin = |pointer: &str| conversion.reverse.origin(pointer).into_owned();

        assert_eq!(
            origin("/paths/~1p/get/parameters/0/content/text~1plain/schema/items"),
            "/paths/~1p/get/parameters/0/items"
        );
        assert_eq!(
            origin("/paths/~1p/get/parameters/0/content/text~1plain"),
            "/paths/~1p/get/parameters/0"
        );
        assert_eq!(
            origin("/paths/~1p/get/parameters/0/style"),
            "/paths/~1p/get/parameters/0/style"
        );
    }

    #[test]
    fn style_and_explode_map_to_collection_format() {
        let conversion = operation(
            json!([{ "name": "v", "in": "query", "type": "array", "collectionFormat": "multi" }]),
        );

        assert_eq!(
            conversion
                .reverse
                .origin("/paths/~1p/get/parameters/0/explode"),
            "/paths/~1p/get/parameters/0/collectionFormat"
        );
        assert_eq!(
            conversion
                .reverse
                .origin("/paths/~1p/get/parameters/0/style"),
            "/paths/~1p/get/parameters/0/collectionFormat"
        );
    }

    #[test]
    fn a_nested_collection_format_makes_the_parameter_a_caller_serialized_string() {
        let conversion = operation(json!([
            {
                "name": "m", "in": "query", "type": "array", "collectionFormat": "multi",
                "items": {
                    "type": "array", "collectionFormat": "pipes", "x-k": 1,
                    "items": { "type": "array", "collectionFormat": "multi", "items": { "type": "string" } }
                }
            },
            {
                "name": "h", "in": "header", "type": "array", "collectionFormat": "tsv",
                "items": { "type": "array", "collectionFormat": "csv", "items": { "type": "integer" } }
            }
        ]));

        assert_eq!(
            listed(&conversion),
            concat!(
                r#"[{"name":"m","in":"query","content":{"text/plain":{"schema":{"type":"array","items":{"type":"array","x-k":1,"items":{"type":"array","items":{"type":"string"}}}}}}},"#,
                r#"{"name":"h","in":"header","content":{"text/plain":{"schema":{"type":"array","items":{"type":"array","items":{"type":"integer"}}}}}}]"#
            )
        );
        let nested = "nests a collectionFormat inside items, which OpenAPI 3.0 cannot express; it becomes a string the caller serializes";
        assert_eq!(
            diagnostics(&conversion),
            vec![
                (
                    "OASTS2102",
                    Severity::Error,
                    "items.collectionFormat must be csv, ssv, tsv, or pipes",
                    SOURCE,
                    "/paths/~1p/get/parameters/0/items/items/collectionFormat"
                ),
                (
                    "OASTS2311",
                    Severity::Warning,
                    format!("parameter 'm' {nested}").as_str(),
                    SOURCE,
                    "/paths/~1p/get/parameters/0/items/collectionFormat"
                ),
                (
                    "OASTS2311",
                    Severity::Warning,
                    "parameter 'h' uses collectionFormat 'tsv', which OpenAPI 3.0 cannot express on a header parameter; it becomes a string the caller serializes",
                    SOURCE,
                    "/paths/~1p/get/parameters/1/collectionFormat"
                ),
                (
                    "OASTS2311",
                    Severity::Warning,
                    format!("parameter 'h' {nested}").as_str(),
                    SOURCE,
                    "/paths/~1p/get/parameters/1/items/collectionFormat"
                ),
            ]
        );
    }

    #[test]
    fn a_collection_format_on_items_that_are_not_an_array_is_dropped_and_an_invalid_one_reported() {
        let conversion = operation(json!([
            {
                "name": "v", "in": "query", "type": "array",
                "items": { "type": "string", "collectionFormat": "multi" }
            },
            {
                "name": "w", "in": "query", "type": "array",
                "items": { "type": "string", "collectionFormat": "ssv" }
            }
        ]));

        assert_eq!(
            listed(&conversion),
            concat!(
                r#"[{"name":"v","in":"query","schema":{"type":"array","items":{"type":"string"}},"style":"form","explode":false},"#,
                r#"{"name":"w","in":"query","schema":{"type":"array","items":{"type":"string"}},"style":"form","explode":false}]"#
            )
        );
        assert_eq!(
            diagnostics(&conversion),
            vec![(
                "OASTS2102",
                Severity::Error,
                "items.collectionFormat must be csv, ssv, tsv, or pipes",
                SOURCE,
                "/paths/~1p/get/parameters/0/items/collectionFormat"
            )]
        );
    }

    #[test]
    fn a_collection_format_on_a_parameter_that_is_not_an_array_is_dropped_and_an_invalid_one_reported()
     {
        let conversion = operation(json!([
            { "name": "s", "in": "query", "type": "string", "collectionFormat": "pipe" },
            { "name": "t", "in": "path", "required": true, "type": "integer", "collectionFormat": "tsv" },
            { "name": "u", "in": "header", "type": "string", "collectionFormat": "multi" }
        ]));

        assert_eq!(
            listed(&conversion),
            concat!(
                r#"[{"name":"s","in":"query","schema":{"type":"string"}},"#,
                r#"{"name":"t","in":"path","required":true,"schema":{"type":"integer"}},"#,
                r#"{"name":"u","in":"header","schema":{"type":"string"}}]"#
            )
        );
        assert_eq!(
            diagnostics(&conversion),
            vec![
                (
                    "OASTS2102",
                    Severity::Error,
                    "parameter.collectionFormat must be csv, ssv, tsv, pipes, or multi",
                    SOURCE,
                    "/paths/~1p/get/parameters/0/collectionFormat"
                ),
                (
                    "OASTS2102",
                    Severity::Error,
                    "parameter.collectionFormat must be csv, ssv, tsv, or pipes",
                    SOURCE,
                    "/paths/~1p/get/parameters/2/collectionFormat"
                ),
            ]
        );
    }

    #[test]
    fn a_file_parameter_outside_form_data_is_dropped_and_later_indices_shift() {
        let conversion = operation(json!([
            { "name": "f", "in": "query", "type": "file" },
            { "name": "q", "in": "query", "type": "string" }
        ]));

        assert_eq!(
            listed(&conversion),
            r#"[{"name":"q","in":"query","schema":{"type":"string"}}]"#
        );
        assert_eq!(
            diagnostics(&conversion),
            vec![(
                "OASTS2102",
                Severity::Error,
                "parameter.type 'file' is allowed only on formData parameters; the parameter is ignored",
                SOURCE,
                "/paths/~1p/get/parameters/0/type"
            )]
        );
        assert_eq!(
            conversion
                .reverse
                .origin("/paths/~1p/get/parameters/0/schema/type"),
            "/paths/~1p/get/parameters/1/type"
        );
    }

    #[test]
    fn a_location_2_0_does_not_define_drops_the_parameter_and_later_indices_shift() {
        let document = json!({
            "swagger": "2.0",
            "paths": { "/p": { "get": { "parameters": [
                { "name": "c", "in": "cookie", "type": "string", "x-example": "kept" },
                "not a parameter",
                { "name": "f", "in": "cookie", "type": "file" },
                { "name": "n", "type": "string" },
                { "$ref": 5 },
                { "name": "q", "in": "query", "type": "string" }
            ] } } }
        });
        let conversion = converted(document);

        assert_eq!(
            listed(&conversion),
            concat!(
                r#"["not a parameter",{"$ref":5},"#,
                r#"{"name":"q","in":"query","schema":{"type":"string"}}]"#
            )
        );
        assert_eq!(
            conversion.reverse.origin(&format!("{LIST}/2/schema/type")),
            format!("{LIST}/5/type")
        );
        let message =
            "parameter.in must be query, header, path, formData, or body; the parameter is ignored";
        assert_eq!(
            diagnostics(&conversion),
            vec![
                (
                    "OASTS2102",
                    Severity::Error,
                    message,
                    SOURCE,
                    "/paths/~1p/get/parameters/0/in"
                ),
                (
                    "OASTS2102",
                    Severity::Error,
                    message,
                    SOURCE,
                    "/paths/~1p/get/parameters/2/in"
                ),
                (
                    "OASTS2102",
                    Severity::Error,
                    message,
                    SOURCE,
                    "/paths/~1p/get/parameters/3"
                ),
            ]
        );
    }

    #[test]
    fn a_reference_past_a_dropped_location_follows_the_shifted_index() {
        let conversion = converted(json!({
            "swagger": "2.0",
            "paths": {
                "/a": { "get": { "parameters": [
                    { "name": "c", "in": "cookie", "type": "string" },
                    { "name": "q", "in": "query", "type": "string" }
                ] } },
                "/b": { "get": { "parameters": [
                    { "$ref": "#/paths/~1a/get/parameters/1" },
                    { "$ref": "#/paths/~1a/get/parameters/0" }
                ] } }
            },
            "parameters": { "cookie": { "name": "c", "in": "cookie", "type": "string" } }
        }));

        assert_eq!(
            text(&conversion.value["paths"]["/b"]["get"]["parameters"]),
            r##"[{"$ref":"#/paths/~1a/get/parameters/0"}]"##
        );
        assert_eq!(conversion.value.get("components"), None);
        assert_eq!(
            diagnostics(&conversion),
            vec![
                (
                    "OASTS2102",
                    Severity::Error,
                    "parameter.in must be query, header, path, formData, or body; the parameter is ignored",
                    SOURCE,
                    "/paths/~1a/get/parameters/0/in"
                ),
                (
                    "OASTS2102",
                    Severity::Error,
                    "parameter.in must be query, header, path, formData, or body; the parameter is ignored",
                    SOURCE,
                    "/parameters/cookie/in"
                ),
            ]
        );
    }

    #[test]
    fn body_and_form_data_entries_leave_the_list_and_every_kept_element_maps_to_its_2_0_index() {
        let document = json!({
            "swagger": "2.0",
            "paths": { "/p": { "get": { "parameters": [
                { "name": "a", "in": "query", "type": "string" },
                { "name": "b", "in": "body", "schema": { "type": "object" } },
                { "name": "f", "in": "formData", "type": "string" },
                { "name": "h", "in": "header", "type": "integer" }
            ] } } }
        });
        let conversion = converted(document.clone());

        assert_eq!(
            listed(&conversion),
            concat!(
                r#"[{"name":"a","in":"query","schema":{"type":"string"}},"#,
                r#"{"name":"h","in":"header","schema":{"type":"integer"}}]"#
            )
        );
        let origin = |pointer: &str| conversion.reverse.origin(pointer).into_owned();
        assert_eq!(origin(&format!("{LIST}/0/name")), format!("{LIST}/0/name"));
        assert_eq!(origin(&format!("{LIST}/1")), format!("{LIST}/3"));
        assert_eq!(origin(&format!("{LIST}/1/name")), format!("{LIST}/3/name"));
        assert_eq!(origin(&format!("{LIST}/1/schema")), format!("{LIST}/3"));
        assert_eq!(
            origin(&format!("{LIST}/1/schema/type")),
            format!("{LIST}/3/type")
        );

        let root = object(&document);
        let mut converter = Converter::new(root, SOURCE, None);
        let get = object(&root["paths"]["/p"]["get"]);
        let parameters = converter.operation_parameters(get, "/paths/~1p/get", &[]);
        let set_aside = parameters
            .request_body
            .iter()
            .map(|parameter| {
                (
                    parameter.location,
                    parameter.parameter,
                    parameter.pointer.as_str(),
                    parameter.origin.as_str(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            set_aside,
            vec![
                (
                    BodyLocation::Body,
                    object(&root["paths"]["/p"]["get"]["parameters"][1]),
                    "/paths/~1p/get/parameters/1",
                    "/paths/~1p/get/parameters/1"
                ),
                (
                    BodyLocation::FormData,
                    object(&root["paths"]["/p"]["get"]["parameters"][2]),
                    "/paths/~1p/get/parameters/2",
                    "/paths/~1p/get/parameters/2"
                ),
            ]
        );
    }

    #[test]
    fn a_list_emptied_by_removals_is_omitted_and_one_written_empty_is_kept() {
        let conversion = converted(json!({
            "swagger": "2.0",
            "paths": {
                "/emptied": {
                    "parameters": [{ "name": "b", "in": "body", "schema": {} }],
                    "post": { "summary": "s", "parameters": [{ "name": "f", "in": "formData", "type": "string" }], "responses": {} }
                },
                "/empty": { "parameters": [], "get": { "parameters": [], "responses": {} } },
                "/scalar": { "parameters": "not a list", "get": { "parameters": 7 } }
            }
        }));

        assert_eq!(
            text(&conversion.value["paths"]),
            concat!(
                r#"{"/emptied":{"post":{"summary":"s","requestBody":{"content":{"application/json":{"schema":{}}}},"responses":{}}},"#,
                r#""/empty":{"parameters":[],"get":{"parameters":[],"responses":{}}},"#,
                r#""/scalar":{"parameters":"not a list","get":{"parameters":7}}}"#
            )
        );
    }

    #[test]
    fn path_level_parameters_stay_and_their_body_and_form_entries_merge_into_each_operation() {
        let document = json!({
            "swagger": "2.0",
            "parameters": {
                "shared": { "name": "f2", "in": "formData", "type": "string" }
            },
            "paths": { "/p": {
                "get": { "parameters": [
                    { "name": "f1", "in": "formData", "type": "integer" },
                    { "name": "h", "in": "header", "type": "string" }
                ] },
                "parameters": [
                    { "name": "q", "in": "query", "type": "string" },
                    { "name": "payload", "in": "body", "schema": {} },
                    { "name": "f1", "in": "formData", "type": "string" },
                    { "$ref": "#/parameters/shared" },
                    { "name": "z", "in": "query", "type": "boolean" }
                ],
                "post": { "parameters": [{ "$ref": "#/parameters/shared" }] },
                "put": {}
            } }
        });
        let conversion = converted(document.clone());

        assert_eq!(
            text(&conversion.value["paths"]["/p"]),
            concat!(
                r#"{"get":{"parameters":[{"name":"h","in":"header","schema":{"type":"string"}}],"#,
                r#""requestBody":{"content":{"application/json":{"schema":{}}}}},"#,
                r#""parameters":[{"name":"q","in":"query","schema":{"type":"string"}},{"name":"z","in":"query","schema":{"type":"boolean"}}],"#,
                r#""post":{"requestBody":{"content":{"application/json":{"schema":{}}}}},"#,
                r#""put":{"requestBody":{"content":{"application/json":{"schema":{}}}}}}"#
            )
        );
        let origin = |pointer: &str| conversion.reverse.origin(pointer).into_owned();
        assert_eq!(
            origin("/paths/~1p/parameters/1/schema"),
            "/paths/~1p/parameters/4"
        );
        assert_eq!(
            origin("/paths/~1p/get/parameters/0/schema/type"),
            "/paths/~1p/get/parameters/1/type"
        );

        let root = object(&document);
        let mut converter = Converter::new(root, SOURCE, None);
        let path_item = object(&root["paths"]["/p"]);
        let path_list = converter.parameter_list(&path_item["parameters"], "/paths/~1p/parameters");
        let mut merged = |method: &str| {
            converter
                .operation_parameters(
                    object(&path_item[method]),
                    &format!("/paths/~1p/{method}"),
                    &path_list.request_body,
                )
                .request_body
                .into_iter()
                .map(|parameter| (parameter.pointer, parameter.origin))
                .collect::<Vec<_>>()
        };
        let pair = |pointer: &str, origin: &str| (pointer.to_owned(), origin.to_owned());
        assert_eq!(
            merged("get"),
            vec![
                pair("/paths/~1p/parameters/1", "/paths/~1p/parameters/1"),
                pair("/paths/~1p/parameters/3", "/parameters/shared"),
                pair("/paths/~1p/get/parameters/0", "/paths/~1p/get/parameters/0"),
            ]
        );
        assert_eq!(
            merged("post"),
            vec![
                pair("/paths/~1p/parameters/1", "/paths/~1p/parameters/1"),
                pair("/paths/~1p/parameters/2", "/paths/~1p/parameters/2"),
                pair("/paths/~1p/post/parameters/0", "/parameters/shared"),
            ]
        );
        assert_eq!(
            merged("put"),
            vec![
                pair("/paths/~1p/parameters/1", "/paths/~1p/parameters/1"),
                pair("/paths/~1p/parameters/2", "/paths/~1p/parameters/2"),
                pair("/paths/~1p/parameters/3", "/parameters/shared"),
            ]
        );
    }

    #[test]
    fn root_parameters_become_components_and_references_to_them_follow() {
        let conversion = converted(json!({
            "swagger": "2.0",
            "info": { "title": "t", "version": "1" },
            "parameters": {
                "limit": { "name": "limit", "in": "query", "type": "integer", "maximum": 50 },
                "payload": { "name": "payload", "in": "body", "schema": { "type": "object" } },
                "upload": { "name": "upload", "in": "formData", "type": "string", "default": "none" },
                "bad": { "name": "bad", "in": "header", "type": "file" },
                "a b/c": { "name": "odd", "in": "header", "type": "string" }
            },
            "paths": { "/p": { "get": { "parameters": [
                { "$ref": "#/parameters/limit" },
                { "$ref": "#/parameters/payload" },
                { "$ref": "#/parameters/upload" },
                { "$ref": "#/parameters/bad" },
                { "$ref": "#/parameters/Missing" },
                { "$ref": "#/parameters/a%20b~1c", "description": "sibling" },
                { "$ref": "#/parameters%2Flimit" }
            ] } } },
            "definitions": { "A": { "type": "string" } }
        }));

        assert_eq!(
            text(&conversion.value),
            concat!(
                r#"{"openapi":"3.0.4","info":{"title":"t","version":"1"},"#,
                r#""components":{"parameters":{"#,
                r#""limit":{"name":"limit","in":"query","schema":{"type":"integer","maximum":50}},"#,
                r#""upload":{"name":"upload","in":"formData","type":"string","default":"none"},"#,
                r#""a b/c":{"name":"odd","in":"header","schema":{"type":"string"}}},"#,
                r#""requestBodies":{"payload":{"content":{"application/json":{"schema":{"type":"object"}}}}},"#,
                r#""schemas":{"A":{"type":"string"}}},"#,
                r#""paths":{"/p":{"get":{"parameters":["#,
                r##"{"$ref":"#/components/parameters/limit"},"##,
                r##"{"$ref":"#/components/parameters/a%20b~1c"},"##,
                r##"{"$ref":"#/components/parameters/limit"}],"##,
                r#""requestBody":{"content":{"application/json":{"schema":{"type":"object"}}}}}}}}"#
            )
        );
        assert_eq!(
            diagnostics(&conversion),
            vec![
                (
                    "OASTS2102",
                    Severity::Error,
                    "parameter.type 'file' is allowed only on formData parameters; the parameter is ignored",
                    SOURCE,
                    "/parameters/bad/type"
                ),
                (
                    "OASTS2005",
                    Severity::Error,
                    "JSON Pointer '/parameters/Missing' does not resolve",
                    SOURCE,
                    "/parameters/Missing"
                ),
                (
                    "OASTS2301",
                    Severity::Error,
                    "body and form parameters cannot exist together for the same operation; the formData parameters are ignored",
                    SOURCE,
                    "/paths/~1p/get/parameters/2"
                )
            ]
        );
        let origin = |pointer: &str| conversion.reverse.origin(pointer).into_owned();
        assert_eq!(
            origin("/components/parameters/limit/schema/maximum"),
            "/parameters/limit/maximum"
        );
        assert_eq!(
            origin("/components/parameters/upload/default"),
            "/parameters/upload/default"
        );
        assert_eq!(
            origin("/components/parameters/a b~1c/schema"),
            "/parameters/a b~1c"
        );
        assert_eq!(
            origin("/paths/~1p/get/parameters/1/$ref"),
            "/paths/~1p/get/parameters/5/$ref"
        );
        assert_eq!(
            origin("/paths/~1p/get/parameters/2/$ref"),
            "/paths/~1p/get/parameters/6/$ref"
        );
    }

    #[test]
    fn root_parameters_that_are_all_bodies_leave_no_parameters_section_and_a_non_map_is_copied() {
        let moved = converted(json!({
            "swagger": "2.0",
            "parameters": { "payload": { "name": "payload", "in": "body", "schema": {} } },
            "paths": {}
        }));
        let empty = converted(json!({ "swagger": "2.0", "parameters": {} }));
        let listed = converted(json!({ "swagger": "2.0", "parameters": [1] }));

        assert_eq!(
            text(&moved.value),
            r#"{"openapi":"3.0.4","components":{"requestBodies":{"payload":{"content":{"application/json":{"schema":{}}}}}},"paths":{}}"#
        );
        assert_eq!(
            text(&empty.value),
            r#"{"openapi":"3.0.4","components":{"parameters":{}}}"#
        );
        assert_eq!(
            text(&listed.value),
            r#"{"openapi":"3.0.4","components":{"parameters":[1]}}"#
        );
        assert_eq!(
            listed.reverse.origin("/components/parameters/0"),
            "/parameters/0"
        );
    }

    #[test]
    fn a_reference_into_a_parameters_list_follows_the_element_to_its_3_0_index() {
        let conversion = converted(json!({
            "swagger": "2.0",
            "paths": {
                "/a": {
                    "parameters": [
                        { "name": "b", "in": "body", "schema": {} },
                        { "name": "id", "in": "path", "required": true, "type": "string" }
                    ],
                    "get": { "parameters": [
                        { "name": "f", "in": "formData", "type": "string" },
                        { "name": "q", "in": "query", "type": "string" },
                        { "$ref": "#/parameters/limit" }
                    ] }
                },
                "/b": { "get": { "parameters": [
                    { "$ref": "#/paths/~1a/get/parameters/1" },
                    { "$ref": "#/paths/~1a/parameters/1" },
                    { "$ref": "#/paths/~1a/get/parameters/0" },
                    { "$ref": "#/paths/~1b/get/parameters/0" },
                    { "$ref": "#/paths/%7E1a/get/parameters/2" },
                    { "$ref": "#/paths/~1a/get/parameters%2F1" },
                    { "$ref": "#/paths/~1100%25/get/parameters/1" },
                    { "$ref": "#/paths/~1a/get/parameters/1/type" },
                    { "$ref": "#/paths/~1c/x-shared/0" },
                    { "$ref": "#/paths/~1c/get/parameters/0" }
                ] } },
                "/c": {
                    "x-shared": [{ "name": "x", "in": "query", "type": "string" }],
                    "get": { "parameters": [{ "name": "c", "in": "query", "type": "string" }] }
                },
                "/100%": { "get": { "parameters": [
                    { "name": "b", "in": "body", "schema": {} },
                    { "name": "p", "in": "query", "type": "string" }
                ] } }
            },
            "parameters": { "limit": { "name": "limit", "in": "query", "type": "integer" } }
        }));

        assert_eq!(
            text(&conversion.value["paths"]["/b"]["get"]["parameters"]),
            concat!(
                r##"[{"$ref":"#/paths/~1a/get/parameters/0"},"##,
                r##"{"$ref":"#/paths/~1a/parameters/0"},"##,
                r##"{"$ref":"#/paths/~1a/get/parameters/0"},"##,
                r##"{"$ref":"#/components/parameters/limit"},"##,
                r##"{"$ref":"#/paths/~1a/get/parameters/0"},"##,
                r##"{"$ref":"#/paths/~1100%25/get/parameters/0"},"##,
                r##"{"$ref":"#/paths/~1a/get/parameters/1/type"},"##,
                r##"{"name":"x","in":"query","schema":{"type":"string"}},"##,
                r##"{"$ref":"#/paths/~1c/get/parameters/0"}]"##
            )
        );

        let document = json!({
            "swagger": "2.0",
            "paths": { "/a": { "get": { "parameters": [
                { "name": "b", "in": "body", "schema": {} },
                { "$ref": "#/paths/~1a/get/parameters/0" }
            ] } } }
        });
        let root = object(&document);
        let mut converter = Converter::new(root, SOURCE, None);
        let set_aside = converter
            .operation_parameters(object(&root["paths"]["/a"]["get"]), "/paths/~1a/get", &[])
            .request_body
            .into_iter()
            .map(|parameter| (parameter.pointer, parameter.origin))
            .collect::<Vec<_>>();
        assert_eq!(
            set_aside,
            vec![
                (
                    "/paths/~1a/get/parameters/0".to_owned(),
                    "/paths/~1a/get/parameters/0".to_owned()
                ),
                (
                    "/paths/~1a/get/parameters/1".to_owned(),
                    "/paths/~1a/get/parameters/0".to_owned()
                ),
            ]
        );
    }

    #[test]
    fn a_reference_outside_root_parameters_and_paths_lists_becomes_a_converted_copy() {
        let conversion = converted(json!({
            "swagger": "2.0",
            "x-shared": {
                "limit": { "name": "limit", "in": "query", "type": "array", "items": { "type": "integer" }, "x-example": [1] },
                "upload": { "name": "upload", "in": "header", "type": "file" },
                "cookie": { "name": "c", "in": "cookie", "type": "string" }
            },
            "paths": {
                "x-group": [{ "name": "g", "in": "header", "type": "string" }],
                "/p": { "get": { "parameters": [
                    { "$ref": "#/x-shared/limit" },
                    { "$ref": "#/x-shared/upload" },
                    { "$ref": "#/x-shared/cookie" },
                    { "$ref": "#/paths/x-group/0" }
                ] } },
                "/q": { "get": { "parameters": [
                    { "$ref": "#/x-shared/upload" },
                    { "$ref": "#/x-shared/limit" }
                ] } }
            }
        }));

        assert_eq!(
            listed(&conversion),
            concat!(
                r#"[{"name":"limit","in":"query","schema":{"type":"array","items":{"type":"integer"}},"example":[1],"style":"form","explode":false},"#,
                r#"{"name":"g","in":"header","schema":{"type":"string"}}]"#
            )
        );
        assert_eq!(
            text(&conversion.value["paths"]["/q"]["get"]["parameters"]),
            r#"[{"name":"limit","in":"query","schema":{"type":"array","items":{"type":"integer"}},"example":[1],"style":"form","explode":false}]"#
        );
        let origin = |pointer: &str| conversion.reverse.origin(pointer).into_owned();
        assert_eq!(origin(&format!("{LIST}/0")), "/x-shared/limit");
        assert_eq!(
            origin(&format!("{LIST}/0/schema/items/type")),
            "/x-shared/limit/items/type"
        );
        assert_eq!(
            origin(&format!("{LIST}/0/example")),
            "/x-shared/limit/x-example"
        );
        assert_eq!(origin(&format!("{LIST}/0/style")), "/x-shared/limit");
        assert_eq!(origin(&format!("{LIST}/1/name")), "/paths/x-group/0/name");
        assert_eq!(origin("/paths/~1q/get/parameters/0"), "/x-shared/limit");
        assert_eq!(
            diagnostics(&conversion),
            vec![
                (
                    "OASTS2102",
                    Severity::Error,
                    "parameter.type 'file' is allowed only on formData parameters; the parameter is ignored",
                    SOURCE,
                    "/x-shared/upload/type"
                ),
                (
                    "OASTS2102",
                    Severity::Error,
                    "parameter.in must be query, header, path, formData, or body; the parameter is ignored",
                    SOURCE,
                    "/x-shared/cookie/in"
                ),
            ]
        );
    }

    #[test]
    fn a_schema_reference_into_a_converted_parameter_follows_its_keywords_into_schema() {
        let conversion = converted(json!({
            "swagger": "2.0",
            "parameters": {
                "ids": { "name": "ids", "in": "query", "type": "array", "items": { "type": "integer", "items": {} }, "x-doc": {}, "collectionFormat": "csv" },
                "tabbed": { "name": "tabbed", "in": "header", "type": "array", "items": { "type": "string" }, "collectionFormat": "tsv" }
            },
            "paths": { "/a": { "get": { "parameters": [
                { "name": "b", "in": "body", "schema": {} },
                { "name": "q", "in": "query", "type": "array", "items": { "type": "string" } }
            ] } } },
            "definitions": {
                "Items": { "$ref": "#/parameters/ids/items" },
                "Deeper": { "$ref": "#/parameters/ids/items/items" },
                "Name": { "$ref": "#/parameters/ids/name" },
                "Extension": { "$ref": "#/parameters/ids/x-doc" },
                "Whole": { "$ref": "#/parameters/ids" },
                "Format": { "$ref": "#/parameters/ids/collectionFormat" },
                "Missing": { "$ref": "#/parameters/ids/maximum" },
                "Tabbed": { "$ref": "#/parameters/tabbed/items" },
                "Listed": { "$ref": "#/paths/~1a/get/parameters/1/items" }
            }
        }));

        assert_eq!(
            text(&conversion.value["components"]["schemas"]),
            concat!(
                r##"{"Items":{"$ref":"#/components/parameters/ids/schema/items"},"##,
                r##""Deeper":{"$ref":"#/components/parameters/ids/schema/items/items"},"##,
                r##""Name":{"$ref":"#/components/parameters/ids/name"},"##,
                r##""Extension":{"$ref":"#/components/parameters/ids/x-doc"},"##,
                r##""Whole":{"$ref":"#/parameters/ids"},"##,
                r##""Format":{"$ref":"#/parameters/ids/collectionFormat"},"##,
                r##""Missing":{},"##,
                r##""Tabbed":{"$ref":"#/components/parameters/tabbed/content/text~1plain/schema/items"},"##,
                r##""Listed":{"$ref":"#/paths/~1a/get/parameters/0/schema/items"}}"##
            )
        );
    }

    #[test]
    fn a_reference_chain_names_the_parameter_it_ends_at() {
        let conversion = converted(json!({
            "swagger": "2.0",
            "x-alias": { "$ref": "#/parameters/limit" },
            "x-kept": { "$ref": "#/paths/~1q/get/parameters/0" },
            "x-scalar": "not a parameter",
            "paths": {
                "/p": { "get": { "parameters": [
                    { "name": "b", "in": "body", "schema": {} },
                    { "$ref": "#/x-alias" },
                    { "$ref": "#/x-kept" },
                    { "$ref": "#/x-scalar" }
                ] } },
                "/q": { "get": { "parameters": [{ "name": "q", "in": "query", "type": "string" }] } }
            },
            "parameters": { "limit": { "name": "limit", "in": "query", "type": "integer" } }
        }));

        assert_eq!(
            listed(&conversion),
            r##"[{"$ref":"#/components/parameters/limit"},{"$ref":"#/paths/~1q/get/parameters/0"},{"$ref":"#/x-scalar"}]"##
        );
        assert_eq!(
            conversion.reverse.origin(&format!("{LIST}/0")),
            format!("{LIST}/1")
        );
        assert_eq!(
            conversion.reverse.origin(&format!("{LIST}/1")),
            format!("{LIST}/2")
        );
        assert_eq!(conversion.reverse.origin(&format!("{LIST}/2")), "/x-scalar");
        assert!(conversion.diagnostics.is_empty());
    }

    #[test]
    fn tuple_items_on_a_parameter_accept_any_value() {
        let conversion = operation(json!([{
            "name": "t", "in": "query", "type": "array", "items": [{ "type": "string" }]
        }]));

        assert_eq!(
            listed(&conversion),
            r#"[{"name":"t","in":"query","schema":{"type":"array","items":{}},"style":"form","explode":false}]"#
        );
        assert_eq!(
            diagnostics(&conversion),
            vec![(
                "OASTS2332",
                Severity::Warning,
                "array items given as a list of schemas, which OpenAPI 3.0 cannot express; items accept any value",
                SOURCE,
                "/paths/~1p/get/parameters/0/items"
            )]
        );
    }

    #[test]
    fn a_reference_cycle_stays_a_cycle_through_the_shifted_indices() {
        let conversion = operation(json!([
            { "$ref": "#/paths/~1p/get/parameters/1" },
            { "$ref": "#/paths/~1p/get/parameters/0" },
            { "name": "b", "in": "body", "schema": {} },
            { "$ref": "#/paths/~1p/get/parameters/3" }
        ]));

        assert_eq!(
            listed(&conversion),
            concat!(
                r##"[{"$ref":"#/paths/~1p/get/parameters/1"},{"$ref":"#/paths/~1p/get/parameters/0"},"##,
                r##"{"$ref":"#/paths/~1p/get/parameters/2"}]"##
            )
        );
        assert_eq!(
            conversion.reverse.origin("/paths/~1p/get/parameters/2"),
            "/paths/~1p/get/parameters/3"
        );
    }

    #[test]
    fn an_element_whose_reference_is_no_json_pointer_stays_as_written_for_the_loader_to_report() {
        let conversion = operation(json!([
            { "name": "b", "in": "body", "schema": {} },
            { "$ref": "#/parameters/~2" },
            { "$ref": "#anchor" },
            { "name": "q", "in": "query", "type": "string" },
            { "$ref": "#/paths/~1p/get/parameters/3" }
        ]));

        assert_eq!(
            listed(&conversion),
            concat!(
                r##"[{"$ref":"#/parameters/~2"},{"$ref":"#anchor"},"##,
                r##"{"name":"q","in":"query","schema":{"type":"string"}},{"$ref":"#/paths/~1p/get/parameters/2"}]"##
            )
        );
        assert!(conversion.diagnostics.is_empty());
    }

    #[test]
    fn an_element_naming_another_document_keeps_only_its_reference() {
        let element = json!({ "$ref": "frag.yaml#/q", "schema": { "$ref": "missing2.yaml" } });
        let conversion = converted(json!({
            "swagger": "2.0",
            "paths": { "/p": { "get": {
                "parameters": [element],
                "responses": { "200": { "description": "ok" } }
            } } },
            "parameters": { "Q": element }
        }));

        assert_eq!(
            text(&conversion.value),
            concat!(
                r#"{"openapi":"3.0.4","paths":{"/p":{"get":{"parameters":[{"$ref":"frag.yaml#/q"}],"#,
                r#""responses":{"200":{"description":"ok"}}}}},"#,
                r#""components":{"parameters":{"Q":{"$ref":"frag.yaml#/q"}}}}"#
            )
        );
        assert!(conversion.diagnostics.is_empty());
    }

    #[test]
    fn an_element_whose_chain_reaches_a_reference_to_nothing_is_dropped_and_reported_where_it_fails()
     {
        let conversion = converted(json!({
            "swagger": "2.0",
            "parameters": { "Alias": { "$ref": "#/parameters/Missing" } },
            "x-alias": { "$ref": "#/x-missing" },
            "paths": { "/p": { "get": { "parameters": [
                { "name": "b", "in": "body", "schema": {} },
                { "$ref": "#/parameters/Alias", "description": "beside" },
                { "$ref": "#/x-alias" },
                { "$ref": "#/x-gone", "description": "beside" },
                { "name": "q", "in": "query", "type": "string" },
                { "$ref": "#/paths/~1p/get/parameters/4" }
            ] } } }
        }));

        assert_eq!(
            text(&conversion.value),
            concat!(
                r##"{"openapi":"3.0.4","x-alias":{"$ref":"#/x-missing"},"paths":{"/p":{"get":{"parameters":["##,
                r##"{"name":"q","in":"query","schema":{"type":"string"}},{"$ref":"#/paths/~1p/get/parameters/0"}],"##,
                r##""requestBody":{"content":{"application/json":{"schema":{}}}}}}}}"##
            )
        );
        assert_eq!(
            conversion.reverse.origin(&format!("{LIST}/0")),
            format!("{LIST}/4")
        );
        assert_eq!(
            conversion.reverse.origin(&format!("{LIST}/1")),
            format!("{LIST}/5")
        );
        let missing = |message, pointer| ("OASTS2005", Severity::Error, message, SOURCE, pointer);
        assert_eq!(
            diagnostics(&conversion),
            vec![
                missing(
                    "JSON Pointer '/parameters/Missing' does not resolve",
                    "/parameters/Missing"
                ),
                missing("JSON Pointer '/x-missing' does not resolve", "/x-missing"),
                missing("JSON Pointer '/x-gone' does not resolve", "/x-gone"),
            ]
        );
    }

    #[test]
    fn collection_formats_are_checked_against_their_owner() {
        let cases = [
            (
                CollectionOwner::Query,
                "parameter.collectionFormat must be csv, ssv, tsv, pipes, or multi",
            ),
            (
                CollectionOwner::FormData,
                "parameter.collectionFormat must be csv, ssv, tsv, pipes, or multi",
            ),
            (
                CollectionOwner::Path,
                "parameter.collectionFormat must be csv, ssv, tsv, or pipes",
            ),
            (
                CollectionOwner::Header,
                "parameter.collectionFormat must be csv, ssv, tsv, or pipes",
            ),
            (
                CollectionOwner::Items,
                "items.collectionFormat must be csv, ssv, tsv, or pipes",
            ),
            (
                CollectionOwner::ResponseHeader,
                "header.collectionFormat must be csv, ssv, tsv, or pipes",
            ),
        ];
        let document = json!({ "swagger": "2.0" });
        let root = object(&document);
        let written = |format: &str| json!({ "collectionFormat": format });
        for (owner, message) in cases {
            let mut converter = Converter::new(root, SOURCE, None);
            let accepts_multi = matches!(owner, CollectionOwner::Query | CollectionOwner::FormData);
            let read = ["csv", "ssv", "tsv", "pipes", "multi", "pipe"].map(|format| {
                converter.collection_format(object(&written(format)), &format!("/{format}"), owner)
            });

            assert_eq!(
                read,
                [
                    CollectionFormat::Csv,
                    CollectionFormat::Ssv,
                    CollectionFormat::Tsv,
                    CollectionFormat::Pipes,
                    if accepts_multi {
                        CollectionFormat::Multi
                    } else {
                        CollectionFormat::Csv
                    },
                    CollectionFormat::Csv,
                ],
                "{owner:?}"
            );
            let reported = converter
                .diagnostics
                .iter()
                .map(|diagnostic| {
                    (
                        diagnostic.code,
                        diagnostic.message.as_str(),
                        diagnostic.json_pointer.as_deref(),
                    )
                })
                .collect::<Vec<_>>();
            let pipe = ("OASTS2102", message, Some("/pipe/collectionFormat"));
            let expected = if accepts_multi {
                vec![pipe]
            } else {
                vec![
                    ("OASTS2102", message, Some("/multi/collectionFormat")),
                    pipe,
                ]
            };
            assert_eq!(reported, expected, "{owner:?}");
        }
    }

    #[test]
    fn query_styles_cover_every_collection_format() {
        assert_eq!(
            [
                CollectionFormat::Csv,
                CollectionFormat::Multi,
                CollectionFormat::Ssv,
                CollectionFormat::Pipes,
                CollectionFormat::Tsv,
            ]
            .map(|format| (format.name(), format.query_style())),
            [
                ("csv", Some(("form", false))),
                ("multi", Some(("form", true))),
                ("ssv", Some(("spaceDelimited", false))),
                ("pipes", Some(("pipeDelimited", false))),
                ("tsv", None),
            ]
        );
    }
}
