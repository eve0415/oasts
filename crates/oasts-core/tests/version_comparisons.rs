//! Production code never tests an OpenAPI line for equality with 3.1.
//!
//! A rule 3.1 introduced holds for every later line too, so it is written `>= OasVersion::V3_1`.
//! An equality test silently sends a 3.2 document down the 3.0 branch, and line coverage cannot
//! notice, because that branch still runs.

use std::fs;
use std::path::{Path, PathBuf};

use syn::visit::{self, Visit};
use syn::{Attribute, BinOp, Expr, ExprBinary, ImplItemFn, Item, Macro};

#[test]
fn production_code_compares_openapi_lines_by_order() {
    let mut paths = Vec::new();
    let crates = workspace_root().join("crates");
    for entry in fs::read_dir(crates).expect("workspace crates should be readable") {
        let source = entry
            .expect("crate entry should be readable")
            .path()
            .join("src");
        if source.is_dir() {
            rust_paths(&source, &mut paths);
        }
    }
    paths.sort();
    assert!(!paths.is_empty(), "no production Rust source found");

    let mut found = Vec::new();
    for path in &paths {
        let text = fs::read_to_string(path).expect("Rust source should be UTF-8");
        let syntax = syn::parse_file(&text).expect("production Rust should parse");
        let mut finder = EqualityFinder::default();
        finder.visit_file(&syntax);
        found.extend(
            finder
                .found
                .into_iter()
                .map(|comparison| format!("{}: {comparison}", path.display())),
        );
    }
    assert!(
        found.is_empty(),
        "compare OpenAPI lines with >= or < OasVersion::V3_1, not == or !=:\n{}",
        found.join("\n")
    );
}

#[derive(Default)]
struct EqualityFinder {
    found: Vec<String>,
}

impl<'ast> Visit<'ast> for EqualityFinder {
    fn visit_item(&mut self, node: &'ast Item) {
        if let Item::Mod(module) = node
            && module.ident == "tests"
        {
            return;
        }
        if !is_test_only(item_attributes(node)) {
            visit::visit_item(self, node);
        }
    }

    fn visit_impl_item_fn(&mut self, node: &'ast ImplItemFn) {
        if !is_test_only(&node.attrs) {
            visit::visit_impl_item_fn(self, node);
        }
    }

    fn visit_expr_binary(&mut self, node: &'ast ExprBinary) {
        let operator = match node.op {
            BinOp::Eq(_) => "==",
            BinOp::Ne(_) => "!=",
            _ => "",
        };
        if !operator.is_empty() && (names_v3_1(&node.left) || names_v3_1(&node.right)) {
            self.found
                .push(format!("a `{operator}` comparison with OasVersion::V3_1"));
        }
        visit::visit_expr_binary(self, node);
    }

    fn visit_macro(&mut self, node: &'ast Macro) {
        // Macro arguments are not parsed as expressions, so their tokens are read as text.
        let text = node.tokens.to_string();
        let tokens = text.split_whitespace().collect::<Vec<_>>();
        let compared = tokens.iter().enumerate().any(|(index, token)| {
            matches!(*token, "==" | "!=")
                && ((index > 0 && tokens[index - 1] == "V3_1")
                    || path_after_ends_in_v3_1(&tokens[index + 1..]))
        });
        if compared {
            self.found.push(text);
        }
        visit::visit_macro(self, node);
    }
}

/// Whether the path spelled at the start of `tokens`, past any `&` or `(`, ends in `V3_1`.
fn path_after_ends_in_v3_1(tokens: &[&str]) -> bool {
    let mut path = tokens
        .iter()
        .skip_while(|token| matches!(**token, "&" | "("))
        .peekable();
    let mut last = None;
    while let Some(segment) = path.next() {
        last = Some(*segment);
        if path.peek() != Some(&&"::") {
            break;
        }
        path.next();
    }
    last == Some("V3_1")
}

/// Whether `expression` names the 3.1 variant, however the path is spelled (`Self::V3_1`, a
/// glob-imported `V3_1`), parenthesized or borrowed.
fn names_v3_1(expression: &Expr) -> bool {
    match expression {
        Expr::Path(path) => path
            .path
            .segments
            .last()
            .is_some_and(|segment| segment.ident == "V3_1"),
        Expr::Paren(inner) => names_v3_1(&inner.expr),
        Expr::Reference(inner) => names_v3_1(&inner.expr),
        _ => false,
    }
}

fn item_attributes(item: &Item) -> &[Attribute] {
    match item {
        Item::Const(item) => &item.attrs,
        Item::Enum(item) => &item.attrs,
        Item::Fn(item) => &item.attrs,
        Item::Impl(item) => &item.attrs,
        Item::Mod(item) => &item.attrs,
        Item::Static(item) => &item.attrs,
        Item::Struct(item) => &item.attrs,
        Item::Trait(item) => &item.attrs,
        Item::Use(item) => &item.attrs,
        _ => &[],
    }
}

/// Whether the item is compiled only for tests: exactly `#[cfg(test)]`. A compound predicate such
/// as `cfg(any(test, target_family = "wasm"))` also ships, so it is scanned.
fn is_test_only(attributes: &[Attribute]) -> bool {
    attributes.iter().any(|attribute| {
        attribute.path().is_ident("cfg")
            && matches!(&attribute.meta, syn::Meta::List(list) if list.tokens.to_string() == "test")
    })
}

fn rust_paths(directory: &Path, paths: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(directory).expect("source directory should be readable") {
        let path = entry.expect("source entry should be readable").path();
        if path.is_dir() {
            rust_paths(&path, paths);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            paths.push(path);
        }
    }
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("oasts-core is inside the workspace crates directory")
        .to_owned()
}
