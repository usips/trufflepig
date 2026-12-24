//! Ancestor chains carried by the preorder walks. `Node::parent` searches down
//! from the root, so climbing with it costs depth squared per identifier.
use tree_sitter::Node;

/// Deepest tree the recursive walks accept; it also bounds every ancestor chain.
const MAX_TREE_DEPTH: usize = 256;

/// A node with the chain above it, ordered from the root down to its parent.
pub(super) struct SyntaxSite<'path, 'tree> {
    pub node: Node<'tree>,
    pub above: &'path [Node<'tree>],
}

impl<'path, 'tree> SyntaxSite<'path, 'tree> {
    pub fn new(node: Node<'tree>, above: &'path [Node<'tree>]) -> Self {
        Self { node, above }
    }

    pub fn parent(&self) -> Option<Node<'tree>> {
        self.above.last().copied()
    }

    /// Ancestors from the parent up to the root.
    pub fn ancestors(&self) -> impl Iterator<Item = Node<'tree>> + use<'path, 'tree> {
        self.above.iter().rev().copied()
    }

    /// The nearest site, this one included, whose kind is listed.
    pub fn nearest(&self, kinds: &[&str]) -> Option<SyntaxSite<'path, 'tree>> {
        if kinds.contains(&self.node.kind()) {
            return Some(Self::new(self.node, self.above));
        }
        self.above
            .iter()
            .rposition(|ancestor| kinds.contains(&ancestor.kind()))
            .map(|depth| Self::new(self.above[depth], &self.above[..depth]))
    }

    pub fn is_within(&self, kinds: &[&str]) -> bool {
        self.nearest(kinds).is_some()
    }
}

/// The parent of `descendant`, found by descending from `site` rather than the root.
pub(super) fn parent_below<'tree>(
    site: &SyntaxSite<'_, 'tree>,
    descendant: Node<'tree>,
) -> Option<Node<'tree>> {
    let mut parent = site.parent();
    let mut current = site.node;
    while current.id() != descendant.id() {
        parent = Some(current);
        current = current.child_with_descendant(descendant)?;
    }
    parent
}

/// Whether the tree is shallow enough for the recursive walks.
pub(super) fn bounded_tree(root: Node<'_>) -> bool {
    let mut cursor = root.walk();
    let mut depth = 0;
    loop {
        if cursor.goto_first_child() {
            depth += 1;
            if depth > MAX_TREE_DEPTH {
                return false;
            }
            continue;
        }
        loop {
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                return true;
            }
            depth -= 1;
        }
    }
}

/// Visits every node in source order. `visit` returns whether to descend.
/// The chain never exceeds the depth [`bounded_tree`] accepted.
pub(super) fn walk_sites<'tree>(
    root: Node<'tree>,
    mut visit: impl FnMut(&SyntaxSite<'_, 'tree>) -> bool,
) {
    let mut cursor = root.walk();
    let mut above = Vec::with_capacity(64);
    loop {
        let node = cursor.node();
        if visit(&SyntaxSite::new(node, &above)) && cursor.goto_first_child() {
            above.push(node);
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return;
            }
            above.pop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(source: &str) -> tree_sitter::Tree {
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_rust::LANGUAGE.into())
            .unwrap();
        parser.parse(source, None).unwrap()
    }

    #[test]
    fn walked_chains_equal_the_parents_of_broken_and_valid_trees() {
        for source in [
            "mod a { impl T for S { fn f(&self) { g(self.x.y(|z| z + 1)); } } }",
            "fn f( { let (a, = b; } } struct ; impl {{ fn",
        ] {
            let tree = parse(source);
            let mut visited = 0;
            walk_sites(tree.root_node(), |site| {
                visited += 1;
                let parents: Vec<_> =
                    std::iter::successors(site.node.parent(), Node::parent).collect();
                assert_eq!(site.ancestors().collect::<Vec<_>>(), parents, "{source}");
                for (depth, top) in site.above.iter().enumerate() {
                    let top = SyntaxSite::new(*top, &site.above[..depth]);
                    assert_eq!(parent_below(&top, site.node), site.node.parent());
                }
                true
            });
            assert!(visited > 20, "{source}");
        }
    }

    #[test]
    fn nesting_past_the_limit_is_refused() {
        let nested = |depth| format!("fn f() {{ {}1{}; }}", "(".repeat(depth), ")".repeat(depth));
        assert!(bounded_tree(parse(&nested(200)).root_node()));
        assert!(!bounded_tree(parse(&nested(5_000)).root_node()));
    }
}
