//! A `parent::` call's list can become cut while its candidates stay the same;
//! an incremental pass must then rewrite the call although its file is untouched.
use super::*;
use crate::store::MAX_CANDIDATES;

#[derive(Clone, Debug, PartialEq, Eq)]
struct ParentCall {
    file: i64,
    candidates: String,
    /// Its provenance says the list was cut.
    cut: bool,
}

fn parent_calls(store: &Store) -> Vec<ParentCall> {
    store
        .conn
        .prepare(
            "SELECT r.file_id,r.candidates,p.value LIKE '%php_candidates_truncated'
             FROM occurrence_resolutions r JOIN provenances p ON p.id=r.provenance_id
             WHERE p.value LIKE 'php_parent_call_candidate%' ORDER BY r.file_id",
        )
        .unwrap()
        .query_map([], |row| {
            Ok(ParentCall {
                file: row.get(0)?,
                candidates: row.get(1)?,
                cut: row.get(2)?,
            })
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

#[test]
fn a_list_cut_by_an_edit_elsewhere_is_marked_as_in_a_rebuild() {
    // Layers of equal order are possible parents of each other. A lookup visits its
    // caller, the other layers and `Base`, and has no visit left for `Root`.
    let layers = MAX_CANDIDATES - 1;
    let mut tree = Tree::new(true);
    let mut xml = String::from("<class_extensions>");
    for index in 0..layers {
        tree.write(
            &format!("src/addons/L{index:02}/I{index:02}.php"),
            format!(
                "<?php namespace L{index:02}; class I{index:02} extends XFCP_I{index:02} {{ public function run() {{ parent::run(); }} }}"
            ),
        );
        xml.push_str(&format!(
            "<extension from_class=\"XF\\Base\" to_class=\"L{index:02}\\I{index:02}\" active=\"1\" execute_order=\"10\"/>"
        ));
    }
    xml.push_str("</class_extensions>");
    tree.write("src/addons/T/_data/class_extensions.xml", xml);
    tree.write(
        "src/XF/Root.php",
        "<?php namespace XF; class Root { public function run() {} }",
    );
    let alone = "<?php namespace XF; class Base {}";
    tree.write("src/XF/Base.php", alone);
    tree.check("whole lists");
    let whole = parent_calls(&tree.store);
    assert_eq!(whole.len(), layers);
    assert!(whole.iter().all(|call| !call.cut));

    tree.write(
        "src/XF/Base.php",
        "<?php namespace XF; class Base extends Root {}",
    );
    tree.check("cut lists");
    let marked: Vec<_> = whole
        .iter()
        .cloned()
        .map(|call| ParentCall { cut: true, ..call })
        .collect();
    assert_eq!(parent_calls(&tree.store), marked, "only the marker changes");

    tree.write("src/XF/Base.php", alone);
    tree.check("whole lists again");
    assert_eq!(parent_calls(&tree.store), whole);
}
