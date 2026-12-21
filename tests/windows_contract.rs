//! Pure checks only: never call the live adapter `report` or `inspect_read_only`.
use wechat_cli::{domain::*, windows::*};

fn conversation() -> Conversation {
    Conversation {
        account_id: "synthetic-account".into(),
        id: "synthetic-group".into(),
        display_name: "private-name-sentinel".into(),
        kind: ConversationKind::Group,
        identity_verified: true,
    }
}

fn observed_window(version: Option<&str>) -> WindowObservation {
    WindowObservation {
        kind: WindowKind::Main,
        process_id: 123,
        client_version: version.map(str::to_owned),
        minimized: true,
        nodes_visited: 11,
        traversal_finished: true,
        lists: vec![ListObservation {
            role: ListRole::Messages,
            realized_items: 5,
            items_with_automation_id: 5,
            item_container: PatternAvailability::Present,
            scroll: PatternAvailability::Present,
        }],
        edit_nodes: 2,
        button_nodes: 2,
        input_edits: 1,
        inputs_with_value_pattern: 1,
        inputs_with_unknown_value_pattern: 0,
        send_buttons: 1,
        sends_with_invoke_pattern: 1,
        sends_with_unknown_invoke_pattern: 0,
        diagnostics: Vec::new(),
    }
}

fn assert_no_business_support(report: &AdapterReport) {
    for capability in [
        &report.lists,
        &report.full_history,
        &report.incremental,
        &report.images,
        &report.send,
        &report.minimized,
        &report.concurrent_use,
        &report.stable_identity,
    ] {
        assert_ne!(capability.support, Support::Supported);
    }
    assert_eq!(report.account_id, None);
}

#[test]
fn inert_factory_does_not_trust_caller_verified_identity_or_text() {
    let mut adapter = create().unwrap(); // no COM/window/WeChat access
    let request = SendRequest {
        operation_id: "synthetic-operation".into(),
        conversation: conversation(),
        in_reply_to: "synthetic-source-message".into(),
        text: "private-body-sentinel".into(),
    };
    let error = adapter.send(&request).unwrap_err();
    assert_eq!(error.code, "WX_UIA_OPERATION_UNAVAILABLE");
    assert_eq!(error.stage, "send");
    assert_eq!(error.conversation_id.as_deref(), Some("synthetic-group"));
    assert!(!error.retryable);
    let serialized = serde_json::to_string(&error).unwrap();
    assert!(!serialized.contains("private-body-sentinel"));
    assert!(!serialized.contains("private-name-sentinel"));
}

#[test]
fn no_arbitrary_media_path_or_false_complete_page() {
    let mut adapter = create().unwrap();
    for locator in [
        r"C:\private-secret.jpg",
        r"\\.\GLOBALROOT\Device\HarddiskVolumeShadowCopy1\secret",
        "../../secret",
        "https://private.invalid/photo",
    ] {
        let media = MediaRef {
            id: "synthetic-media".into(),
            locator: locator.into(),
            quality: MediaQuality::Original,
            mime_type: Some("image/jpeg".into()),
            unavailable_reason: None,
        };
        let error = adapter.fetch_media(&conversation(), &media).unwrap_err();
        assert_eq!(error.stage, "media");
        assert!(!error.to_string().contains(locator));
    }
    for mode in [ReadMode::History, ReadMode::Incremental] {
        assert!(
            adapter
                .read_messages(&ReadRequest {
                    conversation: conversation(),
                    mode,
                    cursor: Some("untrusted-cursor".into()),
                    limit: 100
                })
                .is_err()
        );
    }
    assert!(adapter.list_conversations(None, 100).is_err());
}

#[test]
fn all_patterns_present_still_does_not_prove_business_capabilities() {
    let inspection = UiInspection {
        windows: vec![observed_window(Some("4.1.15.11"))],
        diagnostics: Vec::new(),
    };
    let report = inspection.report();
    assert_no_business_support(&report);
    assert_eq!(report.client_version.as_deref(), Some("4.1.15.11"));
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.code == "WX_UIA_STRUCTURE_OBSERVED")
    );
    let structure = report
        .diagnostics
        .iter()
        .find(|d| d.code == "WX_UIA_STRUCTURE_OBSERVED")
        .unwrap();
    assert!(structure.message.contains("Edit节点=2；Button节点=2"));
    assert!(structure.message.contains("输入候选 Value 存在=1/1"));
    assert!(structure.message.contains("发送候选 Invoke 存在=1/1"));
    let json = serde_json::to_string(&inspection).unwrap();
    // The observation schema has no slots for raw names, text, HWND, runtime ID,
    // AutomationId, process executable paths or file locators.
    let object = serde_json::from_str::<serde_json::Value>(&json).unwrap();
    let window = object["windows"][0].as_object().unwrap();
    assert_eq!(window["edit_nodes"], 2);
    assert_eq!(window["button_nodes"], 2);
    for key in [
        "name",
        "title",
        "text",
        "hwnd",
        "runtime_id",
        "automation_id",
        "path",
        "locator",
    ] {
        assert!(!window.contains_key(key));
    }
}

#[test]
fn empty_partial_and_mixed_version_observations_preserve_uncertainty() {
    assert_no_business_support(
        &UiInspection {
            windows: Vec::new(),
            diagnostics: Vec::new(),
        }
        .report(),
    );
    let mut partial = observed_window(Some("4.1.15.11"));
    partial.traversal_finished = false;
    partial.lists.clear();
    partial.diagnostics.push(Diagnostic::new(
        "WX_UIA_INSPECTION_PARTIAL",
        "windows",
        "inspect_tree",
        "synthetic node limit",
        "not a history boundary",
    ));
    let report = UiInspection {
        windows: vec![partial],
        diagnostics: Vec::new(),
    }
    .report();
    assert_no_business_support(&report);
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.code == "WX_UIA_INSPECTION_PARTIAL")
    );
    for other in [Some("4.1.9.30"), None] {
        let report = UiInspection {
            windows: vec![observed_window(Some("4.1.15.11")), observed_window(other)],
            diagnostics: Vec::new(),
        }
        .report();
        assert_eq!(report.client_version, None);
    }
}
