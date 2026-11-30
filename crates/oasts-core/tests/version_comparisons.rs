//! Production code never tests an OpenAPI line for being exactly 3.1.
//!
//! A rule 3.1 introduced holds for every later line too, so it is written `>= OasVersion::V3_1`.
//! An equality test, or a pattern naming `V3_1` that leaves out `V3_2`, silently sends a 3.2
//! document down the 3.0 branch, and line coverage cannot notice, because that branch still runs.
//! A `match` counts as one pattern across its arms, so an exhaustive one naming both is allowed.

use std::fs;
use std::path::{Path, PathBuf};

use syn::parse::ParseStream;
use syn::punctuated::Punctuated;
use syn::visit::{self, Visit};
use syn::{
    Attribute, BinOp, Expr, ExprBinary, ExprLet, ExprMatch, ExprMethodCall, Ident, ImplItemFn,
    Item, Local, Macro, Pat, PatGuard, PatIdent, Token,
};

mod common;

use common::workspace_root;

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
        found.extend(
            exact_v3_1_tests(&text)
                .into_iter()
                .map(|comparison| format!("{}: {comparison}", path.display())),
        );
    }
    assert!(
        found.is_empty(),
        "compare OpenAPI lines with >= or < OasVersion::V3_1, not with == or != or a pattern that leaves out V3_2:\n{}",
        found.join("\n")
    );
}

#[test]
fn every_spelling_of_an_exact_v3_1_test_is_found() {
    for (source, found) in [
        ("fn f() { a == OasVersion::V3_1; }", 1),
        ("fn f() { assert!(V3_1 != a); }", 1),
        ("fn f() { matches!(v, OasVersion::V3_1); }", 1),
        (
            "fn f() { matches!(v, OasVersion::V3_1 | OasVersion::V3_0); }",
            1,
        ),
        ("fn f() { matches!(v, Some(V3_1) if ready); }", 1),
        ("fn f() { debug_assert!(matches!(v, V3_1)); }", 1),
        (
            "fn f() { matches!(v, OasVersion::V3_1 | OasVersion::V3_2); }",
            0,
        ),
        ("fn f() { if let OasVersion::V3_1 = v {} }", 1),
        (
            "fn f() { if ready && let Some(OasVersion::V3_1) = v {} }",
            1,
        ),
        ("fn f() { while let V3_1 = next() {} }", 1),
        ("fn f() { let OasVersion::V3_1 = v else { return }; }", 1),
        (
            "fn f() { if let OasVersion::V3_1 | OasVersion::V3_2 = v {} }",
            0,
        ),
        ("fn f() { if let OasVersion::V3_0 = v {} }", 0),
        ("fn f() { match v { OasVersion::V3_1 => 1, _ => 0 }; }", 1),
        (
            "fn f() { match v { V3_0 => 0, V3_1 => 1, other => 2 }; }",
            1,
        ),
        (
            "fn f() { match v { OasVersion::V3_1 | OasVersion::V3_2 => 1, _ => 0 }; }",
            0,
        ),
        ("fn f() { match v { V3_0 => 0, V3_1 => 1, V3_2 => 2 }; }", 0),
        ("fn f() { match v { V3_0 => 0, _ => 1 }; }", 0),
        (
            "fn f() { match node { Any if v >= OasVersion::V3_1 => 1, _ => 0 }; }",
            0,
        ),
        (
            "fn f() { match node { Any if v == OasVersion::V3_1 => 1, _ => 0 }; }",
            1,
        ),
        ("fn f() { v >= OasVersion::V3_1; }", 0),
        (
            "#[cfg(test)] mod checks { fn f() { matches!(v, V3_1); } }",
            0,
        ),
        (
            "impl Probe { #[cfg(test)] fn f() { matches!(v, V3_1); } }",
            0,
        ),
        ("fn f() { v == &OasVersion::V3_1; }", 1),
        ("fn f() { v == (OasVersion::V3_1); }", 1),
        ("fn f() { version == Some(OasVersion::V3_1); }", 1),
        ("fn f() { v.eq(&OasVersion::V3_1); }", 1),
        ("fn f() { assert_eq!(v, OasVersion::V3_1); }", 1),
        ("fn f() { debug_assert_ne!(OasVersion::V3_1, v); }", 1),
        ("fn f() { std::matches!(v, OasVersion::V3_1); }", 1),
        (
            "fn f() { matches!(o, Some(v) if v == OasVersion::V3_1); }",
            1,
        ),
        (
            "fn f() { tracing::debug!(target: \"x\", \"{}\", v == OasVersion::V3_1); }",
            1,
        ),
        (
            "fn f() { match o { Some(V3_1) => 1, Some(_) | None => 0 }; }",
            1,
        ),
        (
            "fn f() { match (v, f) { (V3_1, _) => 1, (_, _) => 0 }; }",
            1,
        ),
    ] {
        assert_eq!(exact_v3_1_tests(source).len(), found, "{source}");
    }
}

/// Every place `source` tests an OpenAPI line for being exactly 3.1, outside test-only code.
fn exact_v3_1_tests(source: &str) -> Vec<String> {
    let syntax = syn::parse_file(source).expect("production Rust should parse");
    let mut finder = ExactV31Finder::default();
    finder.visit_file(&syntax);
    finder.found
}

#[derive(Default)]
struct ExactV31Finder {
    found: Vec<String>,
}

impl ExactV31Finder {
    fn check_pattern(&mut self, pattern: &Pat, construct: &str) {
        let variants = Variants::in_pattern(pattern);
        if variants.v3_1 && !variants.v3_2 {
            self.found
                .push(format!("{construct} naming OasVersion::V3_1 without V3_2"));
        }
    }
}

impl<'ast> Visit<'ast> for ExactV31Finder {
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

    fn visit_expr_method_call(&mut self, node: &'ast ExprMethodCall) {
        if matches!(node.method.to_string().as_str(), "eq" | "ne")
            && (names_v3_1(&node.receiver) || node.args.iter().any(names_v3_1))
        {
            self.found.push(format!(
                "a `.{}` comparison with OasVersion::V3_1",
                node.method
            ));
        }
        visit::visit_expr_method_call(self, node);
    }

    fn visit_expr_let(&mut self, node: &'ast ExprLet) {
        self.check_pattern(&node.pat, "an `if let` or `while let` pattern");
        visit::visit_expr_let(self, node);
    }

    fn visit_local(&mut self, node: &'ast Local) {
        if node
            .init
            .as_ref()
            .is_some_and(|init| init.diverge.is_some())
        {
            self.check_pattern(&node.pat, "a `let ... else` pattern");
        }
        visit::visit_local(self, node);
    }

    fn visit_expr_match(&mut self, node: &'ast ExprMatch) {
        // A match that names `V3_1` and compiles without naming `V3_2` sends 3.2 to an arm written
        // for something else, whatever that arm's pattern looks like.
        let named = node
            .arms
            .iter()
            .map(|arm| Variants::in_pattern(&arm.pat))
            .fold(Variants::default(), Variants::union);
        if named.v3_1 && !named.v3_2 {
            self.found
                .push("a `match` naming OasVersion::V3_1 without V3_2".to_owned());
        }
        visit::visit_expr_match(self, node);
    }

    fn visit_macro(&mut self, node: &'ast Macro) {
        let name = node
            .path
            .segments
            .last()
            .map(|segment| segment.ident.to_string())
            .unwrap_or_default();
        if name == "matches" {
            if let Ok((pattern, guard)) = node.parse_body_with(matches_pattern) {
                self.check_pattern(&pattern, "a `matches!` pattern");
                if let Some(guard) = guard {
                    self.visit_expr(&guard);
                }
            }
            return;
        }
        // Arguments that parse as expressions are visited as code, which also reaches a
        // `matches!` nested in another macro. Anything else is read as text.
        if let Ok(arguments) = node.parse_body_with(Punctuated::<Expr, Token![,]>::parse_terminated)
        {
            let asserts_equality = matches!(
                name.as_str(),
                "assert_eq" | "assert_ne" | "debug_assert_eq" | "debug_assert_ne"
            );
            if asserts_equality && arguments.iter().take(2).any(names_v3_1) {
                self.found
                    .push(format!("an `{name}!` comparison with OasVersion::V3_1"));
            }
            for argument in &arguments {
                self.visit_expr(argument);
            }
            return;
        }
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

/// The pattern and guard of a `matches!(expression, pattern if guard)` invocation.
fn matches_pattern(input: ParseStream) -> syn::Result<(Pat, Option<Expr>)> {
    input.parse::<Expr>()?;
    input.parse::<Token![,]>()?;
    let pattern = Pat::parse_multi_with_leading_vert(input)?;
    let guard = if input.parse::<Option<Token![if]>>()?.is_some() {
        Some(input.parse::<Expr>()?)
    } else {
        None
    };
    input.parse::<Option<Token![,]>>()?;
    Ok((pattern, guard))
}

/// Which of the lines from 3.1 on a pattern names, however the path is spelled.
#[derive(Clone, Copy, Default)]
struct Variants {
    v3_1: bool,
    v3_2: bool,
}

impl Variants {
    fn in_pattern(pattern: &Pat) -> Self {
        let mut variants = Self::default();
        variants.visit_pat(pattern);
        variants
    }

    const fn union(self, other: Self) -> Self {
        Self {
            v3_1: self.v3_1 || other.v3_1,
            v3_2: self.v3_2 || other.v3_2,
        }
    }

    fn record(&mut self, ident: &Ident) {
        self.v3_1 |= ident == "V3_1";
        self.v3_2 |= ident == "V3_2";
    }
}

impl<'ast> Visit<'ast> for Variants {
    fn visit_path(&mut self, node: &'ast syn::Path) {
        if let Some(segment) = node.segments.last() {
            self.record(&segment.ident);
        }
        visit::visit_path(self, node);
    }

    // A guard is an expression the comparison check already reads; only the pattern counts here.
    fn visit_pat_guard(&mut self, node: &'ast PatGuard) {
        self.visit_pat(&node.pat);
    }

    // A glob-imported variant in a pattern parses as a binding, not a path.
    fn visit_pat_ident(&mut self, node: &'ast PatIdent) {
        self.record(&node.ident);
        visit::visit_pat_ident(self, node);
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
/// glob-imported `V3_1`), parenthesized, borrowed or wrapped.
fn names_v3_1(expression: &Expr) -> bool {
    match expression {
        Expr::Path(path) => path
            .path
            .segments
            .last()
            .is_some_and(|segment| segment.ident == "V3_1"),
        Expr::Paren(inner) => names_v3_1(&inner.expr),
        Expr::Reference(inner) => names_v3_1(&inner.expr),
        // A variant wrapped in a constructor, such as `Some(OasVersion::V3_1)`.
        Expr::Call(call) => call.args.iter().any(names_v3_1),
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
