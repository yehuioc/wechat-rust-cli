//! Anonymous, bounded observation. Nothing in this module grants a UI action.
use super::*;
// The observed composer includes nested toolbar wrappers before later draft
// siblings. Keep enough room for that structure while bounding work and output.
// 256 also preserves the existing u8 parent-index representation (0..=255).
pub(in crate::windows) const MAX_NODES: usize = 256;
pub(in crate::windows) const MAX_DEPTH: u8 = 16;
// Resource cap for malformed/deep provider trees; the stopping boundary for a
// normal tree is the verified chat root, not an assumed UI nesting depth.
const MAX_ANCESTOR_STEPS: usize = 32;

pub(in crate::windows) trait Ancestry {
    type Node: Clone;
    fn parent(&mut self, node: &Self::Node) -> std::result::Result<Self::Node, ComposerScope>;
    fn same(&mut self, a: &Self::Node, b: &Self::Node) -> std::result::Result<bool, ComposerScope>;
    fn boundary(&mut self, node: &Self::Node) -> std::result::Result<bool, ComposerScope>;
}

/// Walk both parent chains until their nearest common ancestor or the real
/// chat boundary. Never enumerate descendants while locating that ancestor.
pub(in crate::windows) fn find_composer<T: Ancestry>(
    tree: &mut T,
    input: T::Node,
    send: T::Node,
) -> (Option<T::Node>, ComposerScope) {
    let found = (|| -> std::result::Result<T::Node, ComposerScope> {
        let mut paths = [vec![input], vec![send]];
        let mut ended = [false, false];
        let mut steps = 0;
        while !ended.iter().all(|done| *done) {
            for side in 0..2 {
                if ended[side] {
                    continue;
                }
                if steps == MAX_ANCESTOR_STEPS {
                    return Err(ComposerScope::AncestorLimit);
                }
                steps += 1;
                let parent = tree.parent(paths[side].last().unwrap())?;
                if tree.boundary(&parent)? {
                    ended[side] = true;
                    continue;
                }
                for seen in &paths[side] {
                    if tree.same(&parent, seen)? {
                        return Err(ComposerScope::CycleDetected);
                    }
                }
                let other = 1 - side;
                if tree.same(&parent, &paths[other][0])? {
                    // An input/send role cannot itself be the composer.
                    return Err(ComposerScope::QueryFailed);
                }
                for ancestor in paths[other].iter().skip(1) {
                    if tree.same(&parent, ancestor)? {
                        return Ok(parent);
                    }
                }
                paths[side].push(parent);
            }
        }
        Err(ComposerScope::ChatRootRejected)
    })();
    match found {
        Ok(node) => (Some(node), ComposerScope::BoundedCommonAncestor),
        Err(scope) => (None, scope),
    }
}

pub(in crate::windows) trait Tree {
    type Node: Clone;
    fn verify(&mut self, node: &Self::Node) -> std::result::Result<(), InputTreeStop>;
    fn properties(&mut self, node: &Self::Node) -> (InputInspectionNode, u8);
    fn first(
        &mut self,
        node: &Self::Node,
    ) -> std::result::Result<Option<Self::Node>, InputTreeStop>;
    fn next(&mut self, node: &Self::Node)
    -> std::result::Result<Option<Self::Node>, InputTreeStop>;
}
pub(in crate::windows) fn collect<T: Tree>(
    tree: &mut T,
    root: T::Node,
    remaining: &mut usize,
) -> InputInspectionTree {
    let mut out = InputInspectionTree {
        nodes: Vec::new(),
        stop: InputTreeStop::Complete,
        property_errors: 0,
    };
    let mut stack = vec![(root, None, 0u8)];
    while let Some((node, parent, depth)) = stack.pop() {
        if *remaining == 0 {
            out.stop = InputTreeStop::NodeLimit;
            break;
        }
        if let Err(stop) = tree.verify(&node) {
            out.stop = stop;
            break;
        }
        let index = out.nodes.len() as u8;
        let (mut facts, errors) = tree.properties(&node);
        facts.parent = parent;
        facts.depth = depth;
        out.property_errors = out.property_errors.saturating_add(errors);
        *remaining -= 1;
        // Never leave the requested root through a sibling, and never visit a
        // message-list subtree through a candidate composer ancestor.
        let child = tree.first(&node);
        facts.has_children = match &child {
            Ok(Some(_)) => InspectionBool::Yes,
            Ok(None) => InspectionBool::No,
            Err(
                InputTreeStop::TimeLimit
                | InputTreeStop::NodeLimit
                | InputTreeStop::DepthLimit
                | InputTreeStop::ByteLimit,
            ) => InspectionBool::Truncated,
            Err(_) => InspectionBool::Error,
        };
        let unsafe_list = facts.role == InputNodeRole::Other && facts.control_type == Some(50008);
        out.nodes.push(facts);
        if parent.is_some() {
            match tree.next(&node) {
                Ok(Some(next)) => stack.push((next, parent, depth)),
                Ok(None) => {}
                Err(stop) => {
                    if out.stop == InputTreeStop::Complete {
                        out.stop = stop;
                    }
                }
            }
        }
        match child {
            Ok(Some(child)) if !unsafe_list && depth < MAX_DEPTH => {
                stack.push((child, Some(index), depth + 1))
            }
            Ok(Some(_)) => {
                if out.stop == InputTreeStop::Complete {
                    out.stop = if unsafe_list {
                        InputTreeStop::ScopeBoundary
                    } else {
                        InputTreeStop::DepthLimit
                    };
                }
            }
            Ok(None) => {}
            Err(stop) => {
                if out.stop == InputTreeStop::Complete {
                    out.stop = stop;
                }
            }
        }
    }
    out
}
pub(in crate::windows) fn empty_tree(stop: InputTreeStop) -> InputInspectionTree {
    InputInspectionTree {
        nodes: Vec::new(),
        stop,
        property_errors: 0,
    }
}
pub(in crate::windows) fn blank() -> InputInspection {
    InputInspection {
        value_empty: InspectionBool::Unknown,
        object_replacement: InspectionBool::Unknown,
        input_anchor: InspectionBool::Unknown,
        text_range_degenerate: InspectionBool::Unknown,
        text_range_reports_objects: InspectionBool::Unknown,
        scope: ComposerScope::InputOnly,
        scope_unverified: true,
        quote_banner: InspectionBool::Unknown,
        input_tree: empty_tree(InputTreeStop::QueryFailed),
        composer_tree: None,
        byte_truncated: false,
    }
}
pub(in crate::windows) fn bool_fact(value: bool) -> InspectionBool {
    if value {
        InspectionBool::Yes
    } else {
        InspectionBool::No
    }
}

fn quote_in(tree: &InputInspectionTree) -> bool {
    tree.nodes.iter().enumerate().any(|(index, node)| {
        if node.class != InputFixedClass::ReferView {
            return false;
        }
        let mut parent = node.parent;
        for _ in 0..=MAX_DEPTH {
            let Some(p) = parent else {
                return false;
            };
            let p = p as usize;
            if p >= index || p >= tree.nodes.len() {
                return false;
            }
            if tree.nodes[p].class == InputFixedClass::ComposeReferView {
                return true;
            }
            parent = tree.nodes[p].parent;
        }
        false
    })
}

/// Rebuild a fixed schema, reject invalid topology, and cap the combined list.
/// Unknown JSON members and strings are rejected by the domain serde types.
pub(in crate::windows) fn normalize(mut value: InputInspection) -> InputInspection {
    let mut remaining = MAX_NODES;
    fn clean(tree: &mut InputInspectionTree, remaining: &mut usize) {
        let max = tree.nodes.len().min(*remaining);
        if tree.nodes.len() > max {
            tree.nodes.truncate(max);
            tree.stop = InputTreeStop::NodeLimit;
        }
        let mut valid = tree.nodes.len();
        for (i, node) in tree.nodes.iter().enumerate() {
            let topology = if i == 0 {
                node.parent.is_none() && node.depth == 0
            } else {
                node.parent.is_some_and(|p| {
                    (p as usize) < i && node.depth == tree.nodes[p as usize].depth + 1
                })
            };
            if !topology || node.depth > MAX_DEPTH {
                valid = i;
                break;
            }
        }
        if valid < tree.nodes.len() {
            tree.nodes.truncate(valid);
            tree.stop = InputTreeStop::QueryFailed;
        }
        for node in &mut tree.nodes {
            if node
                .control_type
                .is_some_and(|t| !(50000..=50100).contains(&t))
            {
                node.control_type = None;
                tree.property_errors = tree.property_errors.saturating_add(1);
            }
        }
        *remaining -= tree.nodes.len();
    }
    clean(&mut value.input_tree, &mut remaining);
    if let Some(tree) = &mut value.composer_tree {
        clean(tree, &mut remaining);
    }
    value.scope_unverified = true;
    if value.value_empty == InspectionBool::Yes && value.object_replacement == InspectionBool::Yes {
        value.value_empty = InspectionBool::Unknown;
        value.object_replacement = InspectionBool::Unknown;
    }
    if value.scope == ComposerScope::BoundedCommonAncestor && value.composer_tree.is_none() {
        value.scope = ComposerScope::QueryFailed;
    }
    value.quote_banner =
        if quote_in(&value.input_tree) || value.composer_tree.as_ref().is_some_and(quote_in) {
            InspectionBool::Yes
        } else {
            InspectionBool::Unknown
        };
    value
}

pub(in crate::windows) fn trim_one(value: &mut InputInspection) -> bool {
    let tree = if value
        .composer_tree
        .as_ref()
        .is_some_and(|t| !t.nodes.is_empty())
    {
        value.composer_tree.as_mut().unwrap()
    } else {
        &mut value.input_tree
    };
    if tree.nodes.pop().is_none() {
        return false;
    }
    tree.stop = InputTreeStop::ByteLimit;
    value.byte_truncated = true;
    *value = normalize(value.clone());
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Parents {
        links: Vec<usize>,
        queried: Vec<usize>,
        failure: Option<(usize, ComposerScope)>,
    }
    impl Parents {
        fn new(links: Vec<usize>) -> Self {
            Self {
                links,
                queried: vec![],
                failure: None,
            }
        }
    }
    impl Ancestry for Parents {
        type Node = usize;
        fn parent(&mut self, node: &usize) -> std::result::Result<usize, ComposerScope> {
            // A chat root is a stopping boundary, never a new traversal start.
            assert_ne!(*node, 0);
            self.queried.push(*node);
            if let Some((at, failure)) = self.failure {
                if at == *node {
                    return Err(failure);
                }
            }
            Ok(self.links[*node])
        }
        fn same(&mut self, a: &usize, b: &usize) -> std::result::Result<bool, ComposerScope> {
            Ok(a == b)
        }
        fn boundary(&mut self, node: &usize) -> std::result::Result<bool, ComposerScope> {
            Ok(*node == 0)
        }
    }
    #[test]
    fn composer_search_finds_deep_unbalanced_common_ancestor_without_crossing_chat_root() {
        // Input needs five parent steps; send needs two. The former fixed
        // three-step paths could not find this valid common container.
        let mut parents = Parents::new(vec![0, 2, 3, 4, 5, 6, 0, 8, 6]);
        assert_eq!(
            find_composer(&mut parents, 1, 7),
            (Some(6), ComposerScope::BoundedCommonAncestor)
        );
        assert!(!parents.queried.contains(&0));
        // Ancestors above the nearest shared node must not be selected instead.
        let mut parents = Parents::new(vec![0, 2, 3, 0, 2]);
        assert_eq!(
            find_composer(&mut parents, 1, 4),
            (Some(2), ComposerScope::BoundedCommonAncestor)
        );
        let mut parents = Parents::new(vec![0, 0, 0]);
        assert_eq!(
            find_composer(&mut parents, 1, 2),
            (None, ComposerScope::ChatRootRejected)
        );
    }
    #[test]
    fn composer_search_keeps_resource_failures_and_provider_failures_distinct() {
        for failure in [
            ComposerScope::TimeLimit,
            ComposerScope::OwnerChanged,
            ComposerScope::QueryFailed,
        ] {
            let mut parents = Parents::new(vec![0, 3, 3, 0]);
            parents.failure = Some((1, failure));
            assert_eq!(find_composer(&mut parents, 1, 2), (None, failure));
        }
        let mut cycle = Parents::new(vec![0, 2, 1, 0]);
        assert_eq!(
            find_composer(&mut cycle, 1, 3),
            (None, ComposerScope::CycleDetected)
        );
        // A malformed/deep provider cannot consume an unbounded number of
        // parent calls even if every call itself returns quickly.
        let mut links: Vec<usize> = (1..=80).collect();
        links[0] = 0;
        links.push(0);
        links.push(0);
        let mut deep = Parents::new(links);
        assert_eq!(
            find_composer(&mut deep, 1, 81),
            (None, ComposerScope::AncestorLimit)
        );
        assert_eq!(deep.queried.len(), MAX_ANCESTOR_STEPS);
        for value in [
            ComposerScope::Truncated,
            ComposerScope::AncestorLimit,
            ComposerScope::TimeLimit,
            ComposerScope::OwnerChanged,
            ComposerScope::CycleDetected,
        ] {
            let encoded = serde_json::to_string(&value).unwrap();
            assert_eq!(
                serde_json::from_str::<ComposerScope>(&encoded).unwrap(),
                value
            );
        }
    }

    pub(super) fn node(parent: Option<u8>, class: InputFixedClass) -> InputInspectionNode {
        InputInspectionNode {
            parent,
            depth: 0,
            control_type: Some(50026),
            class,
            qt: InspectionBool::Yes,
            viewport_id: InputViewportId::NoMatch,
            role: InputNodeRole::Other,
            is_control: InspectionBool::Yes,
            is_content: InspectionBool::Yes,
            has_children: InspectionBool::Unknown,
            value_pattern: InspectionBool::Unknown,
            text_pattern: InspectionBool::No,
            text2_pattern: InspectionBool::No,
            legacy_pattern: InspectionBool::No,
        }
    }
    struct Fake {
        nodes: Vec<InputInspectionNode>,
        read: Vec<usize>,
        owner_error: Option<usize>,
        child_error: Option<(usize, InputTreeStop)>,
        property_error: bool,
    }
    impl Fake {
        fn new(nodes: Vec<InputInspectionNode>) -> Self {
            Self {
                nodes,
                read: vec![],
                owner_error: None,
                child_error: None,
                property_error: false,
            }
        }
    }
    impl Tree for Fake {
        type Node = usize;
        fn verify(&mut self, n: &usize) -> std::result::Result<(), InputTreeStop> {
            if self.owner_error == Some(*n) {
                Err(InputTreeStop::OwnerChanged)
            } else {
                Ok(())
            }
        }
        fn properties(&mut self, n: &usize) -> (InputInspectionNode, u8) {
            self.read.push(*n);
            let mut out = self.nodes[*n].clone();
            if self.property_error {
                out.control_type = None;
                out.value_pattern = InspectionBool::Error;
            }
            (out, u8::from(self.property_error))
        }
        fn first(&mut self, n: &usize) -> std::result::Result<Option<usize>, InputTreeStop> {
            if let Some((index, stop)) = self.child_error {
                if index == *n {
                    return Err(stop);
                }
            }
            Ok(self
                .nodes
                .iter()
                .position(|node| node.parent == Some(*n as u8)))
        }
        fn next(&mut self, n: &usize) -> std::result::Result<Option<usize>, InputTreeStop> {
            Ok(((*n + 1)..self.nodes.len())
                .find(|i| self.nodes[*i].parent == self.nodes[*n].parent))
        }
    }
    #[test]
    fn all_siblings_and_nested_quote_are_observed_without_leaving_root() {
        let mut tree = Fake::new(vec![
            node(None, InputFixedClass::Other),
            node(Some(0), InputFixedClass::QWidget),
            node(Some(0), InputFixedClass::ComposeReferView),
            node(Some(2), InputFixedClass::ReferView),
            node(Some(0), InputFixedClass::Other),
            node(None, InputFixedClass::ReferView),
        ]);
        let observed = collect(&mut tree, 0, &mut MAX_NODES.clone());
        assert_eq!(tree.read, [0, 1, 2, 3, 4]);
        assert_eq!(observed.stop, InputTreeStop::Complete);
        assert!(quote_in(&observed));
        assert_eq!(observed.nodes[3].parent, Some(2));
        assert_eq!(observed.nodes[3].depth, 2);
        let mut snapshot = blank();
        snapshot.input_tree = observed;
        snapshot = normalize(snapshot);
        assert_eq!(snapshot.quote_banner, InspectionBool::Yes);
        assert!(trim_one(&mut snapshot)); // Remove the unrelated final sibling.
        assert_eq!(snapshot.quote_banner, InspectionBool::Yes);
        assert!(trim_one(&mut snapshot)); // Remove the positive ReferView evidence.
        assert_eq!(snapshot.quote_banner, InspectionBool::Unknown);
        assert_eq!(snapshot.input_tree.stop, InputTreeStop::ByteLimit);
        assert!(snapshot.byte_truncated);
    }
    #[test]
    fn depth_and_message_list_boundaries_preserve_other_siblings() {
        let mut nodes = vec![node(None, InputFixedClass::Other)];
        for i in 0..=MAX_DEPTH {
            nodes.push(node(Some(i), InputFixedClass::Other));
        }
        let sibling = nodes.len();
        nodes.push(node(Some(0), InputFixedClass::Other));
        let mut tree = Fake::new(nodes);
        let out = collect(&mut tree, 0, &mut MAX_NODES.clone());
        assert_eq!(out.stop, InputTreeStop::DepthLimit);
        let expected: Vec<_> = (0..=MAX_DEPTH as usize).chain([sibling]).collect();
        assert_eq!(tree.read, expected);
        tree.nodes[1].control_type = Some(50008);
        tree.read.clear();
        let out = collect(&mut tree, 0, &mut MAX_NODES.clone());
        assert_eq!(out.stop, InputTreeStop::ScopeBoundary);
        assert_eq!(tree.read, [0, 1, sibling]);
        assert_eq!(out.nodes[1].has_children, InspectionBool::Yes);
    }
    #[test]
    fn shared_node_budget_never_becomes_a_complete_empty_composer() {
        let mut nodes = vec![node(None, InputFixedClass::Other)];
        nodes.extend((0..MAX_NODES + 8).map(|_| node(Some(0), InputFixedClass::Other)));
        let mut tree = Fake::new(nodes);
        let mut remaining = MAX_NODES;
        let input = collect(&mut tree, 0, &mut remaining);
        assert_eq!(input.nodes.len(), MAX_NODES);
        assert_eq!(input.stop, InputTreeStop::NodeLimit);
        let composer = collect(&mut tree, 0, &mut remaining);
        assert!(composer.nodes.is_empty());
        assert_eq!(composer.stop, InputTreeStop::NodeLimit);
    }
    #[test]
    fn nested_toolbar_does_not_hide_later_quote_and_send_siblings() {
        let mut nodes = vec![node(None, InputFixedClass::Other)];
        let mut toolbar = node(Some(0), InputFixedClass::Other);
        toolbar.control_type = Some(50021);
        nodes.push(toolbar);
        for _ in 0..10 {
            let mut parent = 1;
            for depth in 2..=6 {
                let index = nodes.len() as u8;
                let mut child = node(Some(parent), InputFixedClass::QWidget);
                child.control_type = Some(if depth % 2 == 0 { 50000 } else { 50026 });
                nodes.push(child);
                parent = index;
            }
        }
        let quote = nodes.len() as u8;
        nodes.push(node(Some(0), InputFixedClass::ComposeReferView));
        nodes.push(node(Some(quote), InputFixedClass::ReferView));
        let mut send = node(Some(0), InputFixedClass::Other);
        send.role = InputNodeRole::Send;
        send.control_type = Some(50000);
        nodes.push(send);
        let expected = nodes.len();
        let mut tree = Fake::new(nodes);
        let out = collect(&mut tree, 0, &mut MAX_NODES.clone());
        assert_eq!(out.stop, InputTreeStop::Complete);
        assert_eq!(out.nodes.len(), expected);
        assert!(quote_in(&out));
        assert_eq!(out.nodes.last().unwrap().role, InputNodeRole::Send);
    }
    #[test]
    fn owner_property_query_and_budget_failures_remain_distinct() {
        let nodes = vec![
            node(None, InputFixedClass::Other),
            node(Some(0), InputFixedClass::Other),
        ];
        let mut tree = Fake::new(nodes.clone());
        tree.owner_error = Some(1);
        let out = collect(&mut tree, 0, &mut MAX_NODES.clone());
        assert_eq!(out.stop, InputTreeStop::OwnerChanged);
        assert_eq!(tree.read, [0]);
        for (stop, fact) in [
            (InputTreeStop::TimeLimit, InspectionBool::Truncated),
            (InputTreeStop::QueryFailed, InspectionBool::Error),
        ] {
            let mut tree = Fake::new(nodes.clone());
            tree.child_error = Some((0, stop));
            let out = collect(&mut tree, 0, &mut MAX_NODES.clone());
            assert_eq!(out.stop, stop);
            assert_eq!(out.nodes[0].has_children, fact);
        }
        let mut tree = Fake::new(nodes);
        tree.property_error = true;
        let out = collect(&mut tree, 0, &mut MAX_NODES.clone());
        assert_eq!(out.property_errors, 2);
        assert!(
            out.nodes
                .iter()
                .all(|n| n.control_type.is_none() && n.value_pattern == InspectionBool::Error)
        );
    }
    #[test]
    fn normalization_rejects_invalid_topology_and_never_claims_absence() {
        let mut out = blank();
        out.scope_unverified = false;
        out.quote_banner = InspectionBool::No;
        out.input_tree = InputInspectionTree {
            nodes: vec![
                node(None, InputFixedClass::Other),
                node(Some(5), InputFixedClass::ReferView),
            ],
            stop: InputTreeStop::Complete,
            property_errors: 0,
        };
        out.input_tree.nodes[0].control_type = Some(-1);
        let out = normalize(out);
        assert!(out.scope_unverified);
        assert_eq!(out.quote_banner, InspectionBool::Unknown);
        assert_eq!(out.input_tree.nodes.len(), 1);
        assert_eq!(out.input_tree.stop, InputTreeStop::QueryFailed);
        assert_eq!(out.input_tree.nodes[0].control_type, None);
        assert_eq!(out.input_tree.property_errors, 1);
    }
    #[test]
    fn schema_has_no_extension_path_for_names_ids_or_text() {
        let clean = serde_json::to_value(blank()).unwrap();
        for field in ["name", "automation_id", "text", "evidence", "body"] {
            let mut bad = clean.clone();
            bad[field] = "private sentinel".into();
            assert!(serde_json::from_value::<InputInspection>(bad).is_err());
            let mut bad_node = serde_json::to_value(node(None, InputFixedClass::Other)).unwrap();
            bad_node[field] = "private sentinel".into();
            assert!(serde_json::from_value::<InputInspectionNode>(bad_node).is_err());
        }
        let mut bad = serde_json::to_value(node(None, InputFixedClass::Other)).unwrap();
        bad["class"] = "arbitrary private class".into();
        assert!(serde_json::from_value::<InputInspectionNode>(bad).is_err());
    }
}
