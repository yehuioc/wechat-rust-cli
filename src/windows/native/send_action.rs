//! Read-only facts about the already matched send button. No action methods.
use super::*;

fn scalar<T: std::fmt::Display>(value: windows::core::Result<T>) -> String {
    match value {
        Ok(value) => value.to_string(),
        Err(error) => format!("error({:08x})", error.code().0 as u32),
    }
}

fn text_fact(
    value: windows::core::Result<windows::core::BSTR>,
    classify: impl FnOnce(&str) -> String,
) -> String {
    match value {
        Ok(value) if value.len() <= 4096 => classify(&value.to_string()),
        Ok(_) => "over_limit".into(),
        Err(error) => format!("error({:08x})", error.code().0 as u32),
    }
}

fn provider_fact(value: &str) -> String {
    let folded = value.to_ascii_lowercase();
    format!(
        "empty={},msaa={},iaccessible={},proxy={},qt={},weixin={}",
        value.is_empty(),
        folded.contains("msaa"),
        folded.contains("iaccessible"),
        folded.contains("proxy"),
        folded.contains("qt"),
        folded.contains("weixin"),
    )
}

fn class_fact(value: &str) -> String {
    match value {
        "mmui::XOutlineButton" | "mmui::XButton" | "QPushButton" | "QToolButton" | "QAbstractButton" => value.into(),
        "" => "empty".into(),
        _ => "other".into(),
    }
}

fn action_fact(value: &str) -> String {
    match value {
        "" => "empty".into(),
        "Press" | "press" | "按下" => "press".into(),
        "Click" | "click" | "单击" | "点击" => "click".into(),
        _ => "other".into(),
    }
}

pub(super) fn inspect(element: &IUIAutomationElement) -> Diagnostic {
    // Provider strings may contain paths. Emit only fixed classifications,
    // never raw strings, button names, text, help, descriptions or values.
    let class = text_fact(unsafe { element.CurrentClassName() }, class_fact);
    let provider = text_fact(unsafe { element.CurrentProviderDescription() }, provider_fact);
    let enabled = scalar(unsafe { element.CurrentIsEnabled() }.map(|v| v.as_bool()));
    let offscreen = scalar(unsafe { element.CurrentIsOffscreen() }.map(|v| v.as_bool()));
    let legacy = match unsafe {
        element.GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(
            UIA_LegacyIAccessiblePatternId,
        )
    } {
        Ok(pattern) => format!(
            "acquired=true,role={},state={},child={},default={}",
            scalar(unsafe { pattern.CurrentRole() }),
            scalar(unsafe { pattern.CurrentState() }),
            scalar(unsafe { pattern.CurrentChildId() }),
            text_fact(unsafe { pattern.CurrentDefaultAction() }, action_fact),
        ),
        Err(error) => format!("acquired=false,error={:08x}", error.code().0 as u32),
    };
    Diagnostic::new(
        "WX_UIA_SEND_ACTION_OBSERVED",
        "windows",
        "inspect_send_action",
        format!("class={class};provider=({provider});enabled={enabled};offscreen={offscreen};legacy=({legacy})"),
        "仅为已匹配发送按钮的只读事实；默认动作和接口存在不证明提交有效，不自动改用其他发送动作",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifications_do_not_emit_provider_paths_or_unknown_text() {
        let private = r"C:\Users\private-person\private-message.txt";
        assert_eq!(class_fact(private), "other");
        assert_eq!(class_fact("mmui::XOutlineButton"), "mmui::XOutlineButton");
        assert_eq!(action_fact(private), "other");
        assert_eq!(
            provider_fact(&format!("MSAA Proxy;{private}")),
            "empty=false,msaa=true,iaccessible=false,proxy=true,qt=false,weixin=false"
        );
        assert_eq!(action_fact(""), "empty");
        assert_eq!(action_fact("按下"), "press");
    }

    #[test]
    fn query_failures_and_oversize_are_not_reported_as_empty() {
        assert_eq!(
            text_fact(Err(windows::core::Error::from_hresult(windows::core::HRESULT(0x80004005u32 as i32))), action_fact),
            "error(80004005)"
        );
        assert_eq!(
            text_fact(Ok(windows::core::BSTR::from("x".repeat(4097))), action_fact),
            "over_limit"
        );
    }
}
