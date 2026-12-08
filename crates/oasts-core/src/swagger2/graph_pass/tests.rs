use std::collections::BTreeSet;

use super::reaches;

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
