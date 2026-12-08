use std::collections::BTreeSet;

use url::Url;

use super::{fragment_pointer, reaches, relative};

#[test]
fn a_reference_between_documents_is_relative_where_they_share_an_origin() {
    let url = |url: &str| Url::parse(url).expect("a URL");
    let base = url("file:///workspace/spec/swagger.yaml");

    assert_eq!(
        [
            "file:///workspace/spec/parameters.yaml",
            "file:///workspace/common/error.yaml#/definitions/E",
            "https://example.com/schemas.yaml#/Pet",
        ]
        .map(|target| relative(&base, &url(target))),
        [
            "parameters.yaml",
            "../common/error.yaml#/definitions/E",
            "https://example.com/schemas.yaml#/Pet",
        ]
    );
}

#[test]
fn a_construct_is_reached_when_a_reached_node_holds_it_lies_inside_it_or_is_it() {
    let images = ["/definitions/A/properties/b", "/paths/~1a"]
        .map(str::to_owned)
        .into_iter()
        .collect::<BTreeSet<_>>();

    assert_eq!(
        [
            "/definitions/A",
            "/definitions/A/properties/b/items",
            "/paths/~1a",
            "/definitions/A2",
            "/definitions",
            "/paths/~1ab",
            "/parameters/X",
        ]
        .map(|anchor| reaches(&images, anchor)),
        [true, true, true, false, true, false, false]
    );
    let root = [String::new()].into_iter().collect::<BTreeSet<_>>();
    assert!(reaches(&root, "/parameters/X"));
}

#[test]
fn a_fragment_names_a_pointer_the_document_itself_or_an_anchor() {
    assert_eq!(
        [
            "a.yaml#/x%25y/~1z",
            "a.yaml",
            "a.yaml#",
            "a.yaml#Pet",
            "a.yaml#%zz"
        ]
        .map(fragment_pointer),
        [
            Some("/x%y/~1z".to_owned()),
            Some(String::new()),
            Some(String::new()),
            None,
            None
        ]
    );
}
