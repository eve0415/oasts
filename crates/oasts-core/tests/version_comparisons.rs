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
        let tokens = node.tokens.to_string();
        if ["==", "!="].iter().any(|operator| {
            tokens.contains(&format!("{operator} OasVersion :: V3_1"))
                || tokens.contains(&format!("OasVersion :: V3_1 {operator}"))
        }) {
            self.found.push(tokens);
        }
        visit::visit_macro(self, node);
    }
}

fn names_v3_1(expression: &Expr) -> bool {
    let Expr::Path(path) = expression else {
        return false;
    };
    let segments = path
        .path
        .segments
        .iter()
        .map(|segment| segment.ident.to_string())
        .collect::<Vec<_>>();
    segments.ends_with(&["OasVersion".to_owned(), "V3_1".to_owned()])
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

fn is_test_only(attributes: &[Attribute]) -> bool {
    attributes.iter().any(|attribute| {
        attribute.path().is_ident("cfg")
            && matches!(
                &attribute.meta,
                syn::Meta::List(list)
                    if list
                        .tokens
                        .to_string()
                        .split(|character: char| !character.is_ascii_alphanumeric() && character != '_')
                        .any(|token| token == "test")
            )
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
