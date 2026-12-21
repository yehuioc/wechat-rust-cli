//! Draft policy over bounded facts shared by native and synthetic UI.
use super::*;
fn refuse(stage: &str) -> Diagnostic {
    let mut d = diagnostic("WX_SEND_DRAFT_STRUCTURE_UNKNOWN");
    d.stage = format!("ds2_{stage}");
    d
}
fn known(v: InspectionBool) -> bool {
    matches!(v, InspectionBool::Yes | InspectionBool::No)
}
fn complete(t: &InputInspectionTree) -> bool {
    t.stop == InputTreeStop::Complete
        && t.property_errors == 0
        && !t.nodes.is_empty()
        && t.nodes.len() <= inspection::MAX_NODES
        && t.nodes.iter().enumerate().all(|(i, n)| {
            let topology = if i == 0 {
                n.parent.is_none() && n.depth == 0
            } else {
                n.parent
                    .is_some_and(|p| (p as usize) < i && n.depth == t.nodes[p as usize].depth + 1)
            };
            topology
                && n.depth <= inspection::MAX_DEPTH
                && n.qt == InspectionBool::Yes
                && n.control_type.is_some()
                && n.class != InputFixedClass::Unknown
                && n.role != InputNodeRole::Unknown
                && n.viewport_id != InputViewportId::Unknown
                && [
                    n.is_control,
                    n.is_content,
                    n.has_children,
                    n.value_pattern,
                    n.text_pattern,
                    n.text2_pattern,
                    n.legacy_pattern,
                ]
                .into_iter()
                .all(known)
                && (n.has_children == InspectionBool::Yes)
                    == t.nodes.iter().any(|c| c.parent == Some(i as u8))
        })
}
fn below(nodes: &[InputInspectionNode], mut i: usize, ancestor: usize) -> bool {
    while i > ancestor {
        let Some(p) = nodes[i].parent else {
            return false;
        };
        i = p as usize;
    }
    i == ancestor
}
fn same_facts(a: &InputInspectionNode, b: &InputInspectionNode) -> bool {
    let mut a = a.clone();
    a.parent = b.parent;
    a.depth = b.depth;
    a == *b
}
/// Plain text may pass for exact readback after our own write; preflight still
/// rejects nonempty Value. Zero reported objects alone never proves emptiness.
pub(in crate::windows) fn check(s: &InputInspection) -> Result<bool> {
    if s.input_anchor != InspectionBool::Yes
        || s.byte_truncated
        || !known(s.value_empty)
        || s.object_replacement != InspectionBool::No
        || s.text_range_degenerate != s.value_empty
        || s.text_range_reports_objects != InspectionBool::No
    {
        return Err(refuse("value_or_objects"));
    }
    if !complete(&s.input_tree) {
        return Err(refuse("input_incomplete"));
    }
    let input = &s.input_tree.nodes;
    if input.len() != 2
        || input[0].role != InputNodeRole::Input
        || input[0].control_type != Some(50004)
        || input[0].value_pattern != InspectionBool::Yes
        || input[0].text_pattern != InspectionBool::Yes
        || input[1].parent != Some(0)
        || input[1].role != InputNodeRole::Other
        || input[1].control_type != Some(50026)
        || input[1].class != InputFixedClass::QWidget
        || !matches!(
            input[1].viewport_id,
            InputViewportId::Qualified | InputViewportId::Bare
        )
        || input[1].has_children != InspectionBool::No
        || input[1].text_pattern != InspectionBool::No
        || input[1].text2_pattern != InspectionBool::No
    {
        return Err(refuse("input_shape"));
    }
    let composer = s
        .composer_tree
        .as_ref()
        .ok_or_else(|| refuse("composer_missing"))?;
    if s.scope != ComposerScope::BoundedCommonAncestor || !complete(composer) {
        return Err(refuse("composer_incomplete"));
    }
    let nodes = &composer.nodes;
    if nodes.iter().any(|n| {
        matches!(
            n.class,
            InputFixedClass::ComposeReferView | InputFixedClass::ReferView
        )
    }) {
        return Err(refuse("quote"));
    }
    let inputs: Vec<_> = nodes
        .iter()
        .enumerate()
        .filter(|(_, n)| n.role == InputNodeRole::Input)
        .map(|(i, _)| i)
        .collect();
    let sends: Vec<_> = nodes
        .iter()
        .enumerate()
        .filter(|(_, n)| n.role == InputNodeRole::Send)
        .map(|(i, _)| i)
        .collect();
    if inputs.len() != 1 || sends.len() != 1 {
        return Err(refuse("roles"));
    }
    let edit = inputs[0];
    let send = sends[0];
    let children: Vec<_> = nodes
        .iter()
        .enumerate()
        .filter(|(_, n)| n.parent == Some(0))
        .map(|(i, _)| i)
        .collect();
    if nodes[0].control_type != Some(50026) || children.len() != 2 {
        return Err(refuse("composer_shape"));
    }
    let toolbar = children
        .iter()
        .copied()
        .find(|i| nodes[*i].control_type == Some(50021))
        .ok_or_else(|| refuse("toolbar"))?;
    let branch = children.iter().copied().find(|i| *i != toolbar).unwrap();
    if !below(nodes, edit, branch)
        || !below(nodes, send, toolbar)
        || nodes[send].control_type != Some(50000)
    {
        return Err(refuse("branches"));
    }
    for (i, n) in nodes.iter().enumerate() {
        if i != edit
            && i != edit + 1
            && (n.text_pattern != InspectionBool::No
                || n.text2_pattern != InspectionBool::No
                || n.viewport_id != InputViewportId::NoMatch
                || !matches!(n.class, InputFixedClass::Other | InputFixedClass::QWidget))
        {
            return Err(refuse("outer_unknown"));
        }
    }
    // Input wrappers form a single chain, with no side region that could hide a draft.
    for (i, n) in nodes
        .iter()
        .enumerate()
        .filter(|(i, _)| below(nodes, *i, branch))
    {
        if i == edit || i == edit + 1 {
            if !same_facts(n, &input[i - edit]) {
                return Err(refuse("input_changed"));
            }
        } else if !below(nodes, edit, i)
            || n.control_type != Some(50026)
            || n.role != InputNodeRole::Other
        {
            return Err(refuse("input_branch"));
        }
    }
    if edit + 1 >= nodes.len()
        || nodes[edit + 1].parent != Some(edit as u8)
        || !same_facts(&nodes[edit + 1], &input[1])
    {
        return Err(refuse("input_changed"));
    }
    // Toolbar wrapping may vary, but arbitrary edits/images/text regions are rejected.
    for (i, n) in nodes
        .iter()
        .enumerate()
        .filter(|(i, _)| below(nodes, *i, toolbar))
    {
        let valid = if i == toolbar {
            n.control_type == Some(50021)
        } else {
            match n.control_type {
                Some(50000 | 50026) => true,
                Some(50020) => {
                    n.has_children == InspectionBool::No
                        && n.parent
                            .is_some_and(|p| nodes[p as usize].control_type == Some(50000))
                }
                _ => false,
            }
        };
        if !valid
            || n.text_pattern != InspectionBool::No
            || n.text2_pattern != InspectionBool::No
            || n.viewport_id != InputViewportId::NoMatch
        {
            return Err(refuse("toolbar_unknown"));
        }
    }
    Ok(s.value_empty == InspectionBool::Yes)
}
#[cfg(test)]
mod tests {
    use super::*;
    fn cases() -> std::collections::BTreeMap<String, InputInspection> {
        serde_json::from_str(include_str!(
            "../../../tests/fixtures/composer-4.1.9.57.json"
        ))
        .unwrap()
    }
    #[test]
    fn observed_empty_passes_but_quote_image_and_file_do_not() {
        let cases = cases();
        assert!(check(&cases["empty"]).unwrap());
        for name in ["quote", "image", "file"] {
            assert!(check(&cases[name]).is_err(), "{name}");
        }
        assert_eq!(cases["file"].input_tree, cases["empty"].input_tree);
    }
    #[test]
    fn incomplete_unknown_or_extra_regions_never_prove_empty() {
        let empty = cases().remove("empty").unwrap();
        let mut variants = Vec::new();
        let mut s = empty.clone();
        s.composer_tree = None;
        variants.push(s);
        let mut s = empty.clone();
        s.input_anchor = InspectionBool::Error;
        variants.push(s);
        let mut s = empty.clone();
        s.composer_tree.as_mut().unwrap().stop = InputTreeStop::TimeLimit;
        variants.push(s);
        let mut s = empty.clone();
        s.input_tree.nodes[1].viewport_id = InputViewportId::NoMatch;
        variants.push(s);
        let mut s = empty.clone();
        s.composer_tree.as_mut().unwrap().property_errors = 1;
        variants.push(s);
        let mut s = empty.clone();
        s.composer_tree.as_mut().unwrap().nodes[30].class = InputFixedClass::Unknown;
        variants.push(s);
        let mut s = empty.clone();
        s.composer_tree.as_mut().unwrap().nodes[30].control_type = Some(50006);
        variants.push(s);
        let mut s = empty.clone();
        s.composer_tree.as_mut().unwrap().nodes[3].has_children = InspectionBool::Yes;
        variants.push(s);
        let mut s = empty.clone();
        s.byte_truncated = true;
        variants.push(s);
        let mut s = empty.clone();
        s.text_range_reports_objects = InspectionBool::Unknown;
        variants.push(s);
        let mut s = empty.clone();
        s.composer_tree.as_mut().unwrap().nodes[30].class = InputFixedClass::ComposeReferView;
        variants.push(s);
        for (i, s) in variants.iter().enumerate() {
            assert!(check(s).is_err(), "variant {i}");
        }
        let mut text = empty;
        text.value_empty = InspectionBool::No;
        text.text_range_degenerate = InspectionBool::No;
        assert!(!check(&text).unwrap());
    }
}
