use super::*;
use crate::windows::sender::inspection::{self as observation, Ancestry, Tree};

fn stop(d: Diagnostic) -> InputTreeStop {
    match d.code.as_str() {
        "WX_SEND_DRAFT_STRUCTURE_LIMIT" | "WX_UIA_INSPECTION_PARTIAL" => InputTreeStop::TimeLimit,
        "WX_UIA_ELEMENT_PROCESS_CHANGED"
        | "WX_UIA_TARGET_INSTANCE_MISMATCH"
        | "WX_UIA_WINDOW_CHANGED" => InputTreeStop::OwnerChanged,
        _ => InputTreeStop::QueryFailed,
    }
}
fn fact(flag: Flag) -> InspectionBool {
    match flag {
        Flag::Known(v) => observation::bool_fact(v),
        Flag::Unsupported => InspectionBool::Unknown,
        Flag::Error => InspectionBool::Error,
        Flag::Skipped => InspectionBool::Truncated,
    }
}

struct Selectors {
    classes: Vec<(InputFixedClass, IUIAutomationCondition)>,
    qt: IUIAutomationCondition,
    qualified: IUIAutomationCondition,
    bare: IUIAutomationCondition,
}
impl Selectors {
    fn new(session: &Session) -> Result<Self> {
        let automation = &session.client.automation;
        let classes = [
            (InputFixedClass::QWidget, "QWidget"),
            (InputFixedClass::QTextEdit, "QTextEdit"),
            (InputFixedClass::QPlainTextEdit, "QPlainTextEdit"),
            (
                InputFixedClass::ValidatorTextEdit,
                "mmui::XValidatorTextEdit",
            ),
            (InputFixedClass::ComposeReferView, "mmui::ComposeReferView"),
            (InputFixedClass::ReferView, "mmui::ReferView"),
        ]
        .into_iter()
        .map(|(kind, value)| {
            Ok((
                kind,
                exact_string_condition(automation, UIA_ClassNamePropertyId, value)?,
            ))
        })
        .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            classes,
            qt: exact_string_condition(automation, UIA_FrameworkIdPropertyId, "Qt")?,
            qualified: exact_string_condition(
                automation,
                UIA_AutomationIdPropertyId,
                "chat_input_field.qt_scrollarea_viewport",
            )?,
            bare: exact_string_condition(
                automation,
                UIA_AutomationIdPropertyId,
                "qt_scrollarea_viewport",
            )?,
        })
    }
}
struct RawObservation<'a> {
    raw: RawInputTree<'a>,
    selectors: &'a Selectors,
}
impl RawObservation<'_> {
    fn matches(
        &self,
        node: &IUIAutomationElement,
        condition: &IUIAutomationCondition,
    ) -> InspectionBool {
        if self.raw.budget().is_err() {
            return InspectionBool::Truncated;
        }
        match condition_matches_element(node, condition) {
            Ok(value) => observation::bool_fact(value),
            Err(_) => InspectionBool::Error,
        }
    }
    fn role(&self, node: &IUIAutomationElement) -> InputNodeRole {
        let automation = &self.raw.session.client.automation;
        if self.raw.budget().is_err() {
            return InputNodeRole::Unknown;
        }
        match unsafe { automation.CompareElements(node, &self.raw.session.input) } {
            Ok(value) if value.as_bool() => return InputNodeRole::Input,
            Err(_) => return InputNodeRole::Unknown,
            _ => {}
        }
        match unsafe { automation.CompareElements(node, &self.raw.session.send) } {
            Ok(value) if value.as_bool() => InputNodeRole::Send,
            Ok(_) => InputNodeRole::Other,
            Err(_) => InputNodeRole::Unknown,
        }
    }
}
impl Tree for RawObservation<'_> {
    type Node = IUIAutomationElement;
    fn verify(&mut self, node: &Self::Node) -> std::result::Result<(), InputTreeStop> {
        self.raw.verify(node).map_err(stop)
    }
    fn first(
        &mut self,
        node: &Self::Node,
    ) -> std::result::Result<Option<Self::Node>, InputTreeStop> {
        self.raw.budget().map_err(stop)?;
        neighbor(&self.raw.walker, node, false).map_err(stop)
    }
    fn next(
        &mut self,
        node: &Self::Node,
    ) -> std::result::Result<Option<Self::Node>, InputTreeStop> {
        self.raw.next(node).map_err(stop)
    }
    fn properties(&mut self, node: &Self::Node) -> (InputInspectionNode, u8) {
        let control_type = self.raw.control_type(node);
        let mut errors = u8::from(control_type.is_err());
        let mut class = InputFixedClass::Other;
        for (kind, condition) in &self.selectors.classes {
            match self.matches(node, condition) {
                InspectionBool::Yes => {
                    class = *kind;
                    break;
                }
                InspectionBool::No => {}
                value => {
                    class = InputFixedClass::Unknown;
                    if value == InspectionBool::Error {
                        errors += 1;
                    }
                    break;
                }
            }
        }
        let qt = self.matches(node, &self.selectors.qt);
        let qualified = self.matches(node, &self.selectors.qualified);
        let bare = if qualified == InspectionBool::No {
            self.matches(node, &self.selectors.bare)
        } else {
            InspectionBool::Unknown
        };
        let viewport_id = match (qualified, bare) {
            (InspectionBool::Yes, _) => InputViewportId::Qualified,
            (InspectionBool::No, InspectionBool::Yes) => InputViewportId::Bare,
            (InspectionBool::No, InspectionBool::No) => InputViewportId::NoMatch,
            _ => InputViewportId::Unknown,
        };
        let flags = [
            UIA_IsControlElementPropertyId,
            UIA_IsContentElementPropertyId,
            UIA_IsValuePatternAvailablePropertyId,
            UIA_IsTextPatternAvailablePropertyId,
            UIA_IsTextPattern2AvailablePropertyId,
            UIA_IsLegacyIAccessiblePatternAvailablePropertyId,
        ]
        .map(|id| fact(self.raw.flag(node, id)));
        errors = errors.saturating_add(
            flags
                .iter()
                .filter(|v| **v == InspectionBool::Error)
                .count() as u8,
        );
        errors = errors.saturating_add(
            [qt, qualified, bare]
                .iter()
                .filter(|v| **v == InspectionBool::Error)
                .count() as u8,
        );
        (
            InputInspectionNode {
                parent: None,
                depth: 0,
                control_type: control_type.ok(),
                class,
                qt,
                viewport_id,
                role: self.role(node),
                is_control: flags[0],
                is_content: flags[1],
                has_children: InspectionBool::Unknown,
                value_pattern: flags[2],
                text_pattern: flags[3],
                text2_pattern: flags[4],
                legacy_pattern: flags[5],
            },
            errors,
        )
    }
}
fn ancestry_error(d: Diagnostic) -> ComposerScope {
    match stop(d) {
        InputTreeStop::TimeLimit => ComposerScope::TimeLimit,
        InputTreeStop::OwnerChanged => ComposerScope::OwnerChanged,
        _ => ComposerScope::QueryFailed,
    }
}
impl Ancestry for RawObservation<'_> {
    type Node = IUIAutomationElement;
    fn parent(&mut self, node: &Self::Node) -> std::result::Result<Self::Node, ComposerScope> {
        self.raw.budget().map_err(ancestry_error)?;
        let parent = unsafe { self.raw.walker.GetParentElement(node) }
            .map_err(|_| ComposerScope::QueryFailed)?;
        self.raw.verify(&parent).map_err(ancestry_error)?;
        Ok(parent)
    }
    fn same(&mut self, a: &Self::Node, b: &Self::Node) -> std::result::Result<bool, ComposerScope> {
        self.raw.budget().map_err(ancestry_error)?;
        unsafe { self.raw.session.client.automation.CompareElements(a, b) }
            .map(|v| v.as_bool())
            .map_err(|_| ComposerScope::QueryFailed)
    }
    fn boundary(&mut self, node: &Self::Node) -> std::result::Result<bool, ComposerScope> {
        let root = self.raw.session.root.clone();
        if self.same(node, &root)? {
            return Ok(true);
        }
        self.raw.budget().map_err(ancestry_error)?;
        self.raw
            .session
            .client
            .selectors
            .window_kind(node)
            .map(|kind| kind.is_some())
            .map_err(|_| ComposerScope::QueryFailed)
    }
}
impl Session {
    pub(super) fn inspect_input(&self, value: Option<&str>, value_error: bool) -> InputInspection {
        let mut out = observation::blank();
        if let Some(value) = value {
            out.value_empty = observation::bool_fact(value.is_empty());
            out.object_replacement = observation::bool_fact(value.contains('\u{fffc}'));
        } else if value_error {
            out.value_empty = InspectionBool::Error;
            out.object_replacement = InspectionBool::Error;
        }
        let observed = (|| -> Result<()> {
            let walker = unsafe { self.client.automation.RawViewWalker() }
                .map_err(|e| os_error("input_inspection_walker", e))?;
            let selectors = Selectors::new(self)?;
            let mut tree = RawObservation {
                raw: RawInputTree {
                    session: self,
                    walker: walker.clone(),
                },
                selectors: &selectors,
            };
            tree.raw.verify(&self.input)?;
            out.input_anchor = tree.matches(&self.input, &self.client.selectors.input);
            let mut remaining = observation::MAX_NODES;
            out.input_tree = observation::collect(&mut tree, self.input.clone(), &mut remaining);
            // Range endpoints are read, not text. Zero embedded objects remains
            // only a provider report: the standard Qt implementation is a stub.
            let text_available = fact(
                tree.raw
                    .flag(&self.input, UIA_IsTextPatternAvailablePropertyId),
            );
            if text_available == InspectionBool::Yes {
                match unsafe {
                    self.input
                        .GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
                }
                .and_then(|pattern| unsafe { pattern.DocumentRange() })
                {
                    Ok(range) => {
                        if tree.raw.budget().is_ok() {
                            out.text_range_degenerate = match unsafe {
                                range.CompareEndpoints(
                                    TextPatternRangeEndpoint_Start,
                                    &range,
                                    TextPatternRangeEndpoint_End,
                                )
                            } {
                                Ok(v) => observation::bool_fact(v == 0),
                                Err(_) => InspectionBool::Error,
                            };
                        } else {
                            out.text_range_degenerate = InspectionBool::Truncated;
                        }
                        if tree.raw.budget().is_ok() {
                            out.text_range_reports_objects = match unsafe { range.GetChildren() }
                                .and_then(|children| unsafe { children.Length() })
                            {
                                Ok(n) if n >= 0 => observation::bool_fact(n > 0),
                                _ => InspectionBool::Error,
                            };
                        } else {
                            out.text_range_reports_objects = InspectionBool::Truncated;
                        }
                    }
                    Err(_) => {
                        out.text_range_degenerate = InspectionBool::Error;
                        out.text_range_reports_objects = InspectionBool::Error;
                    }
                }
            } else if matches!(
                text_available,
                InspectionBool::Error | InspectionBool::Truncated
            ) {
                out.text_range_degenerate = text_available;
                out.text_range_reports_objects = text_available;
            }
            let (composer, scope) =
                observation::find_composer(&mut tree, self.input.clone(), self.send.clone());
            out.scope = scope;
            if let Some(composer) = composer {
                out.composer_tree = Some(observation::collect(&mut tree, composer, &mut remaining));
            }
            if let Err(d) = self.recheck() {
                out.input_tree.stop = stop(d);
                out.input_anchor = if out.input_tree.stop == InputTreeStop::TimeLimit {
                    InspectionBool::Truncated
                } else {
                    InspectionBool::Error
                };
            }
            Ok(())
        })();
        if let Err(d) = observed {
            out.input_tree.stop = stop(d);
            out.input_anchor = if out.input_tree.stop == InputTreeStop::TimeLimit {
                InspectionBool::Truncated
            } else {
                InspectionBool::Error
            };
        }
        observation::normalize(out)
    }
}
