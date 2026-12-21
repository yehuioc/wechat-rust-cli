//! Only fixed reasons and bounded four-integer rectangles cross the child boundary.
use super::*;

const PREFIX: &str = "窗口消息坐标检查拒绝：";
const REASONS: [&str; 9] = [
    "客户区为空或原点不符合坐标约定",
    "按钮矩形为空或反向",
    "按钮矩形不完全位于当前客户区内",
    "按钮中心超出消息的有符号16位坐标范围",
    "按钮所属进程不再匹配",
    "展开模式的按钮被标记为屏幕外",
    "镜像窗口不适用当前坐标转换",
    "布局相对坐标超出整数范围",
    "布局所属进程不再匹配",
];

pub(in crate::windows) fn invalid(reason: &str) -> Diagnostic {
    let mut error = diagnostic("WX_SEND_POST_GEOMETRY_INVALID");
    // An unknown caller reason must not become an arbitrary-text escape hatch.
    if REASONS.contains(&reason) {
        error.message = format!("{PREFIX}{reason}");
    }
    error
}

pub(super) fn normalize(message: &str) -> Option<String> {
    if message.len() > 768 {
        return None;
    }
    let (reason, rectangles) = match message.strip_prefix(PREFIX)?.split_once("；screen=") {
        Some((reason, rectangles)) => (reason, Some(rectangles)),
        None => (message.strip_prefix(PREFIX)?, None),
    };
    if !REASONS.contains(&reason) {
        return None;
    }
    let mut result = invalid(reason).message;
    if let Some(rectangles) = rectangles {
        let (screen, tail) = rectangles.split_once("；mapped=")?;
        let (mapped, client) = tail.split_once("；client=")?;
        let (client, layout) = match client.split_once("；layout=") {
            Some((client, layout)) => (client, Some(layout)),
            None => (client, None),
        };
        let screen: [i32; 4] = serde_json::from_str(screen).ok()?;
        let mapped: [i32; 4] = serde_json::from_str(mapped).ok()?;
        let client: [i32; 4] = serde_json::from_str(client).ok()?;
        result.push_str(&format!(
            "；screen={screen:?}；mapped={mapped:?}；client={client:?}"
        ));
        if let Some(layout) = layout {
            let layout: [i32; 4] = serde_json::from_str(layout).ok()?;
            result.push_str(&format!("；layout={layout:?}"));
        }
    }
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn geometry_diagnostic_allows_only_fixed_reasons_and_bounded_integer_rectangles() {
        let prefix = invalid(REASONS[2]).message;
        let valid = format!(
            "{prefix}；screen=[0, 0, 0, 0]；mapped=[31992, 32000, 31992, 32000]；client=[0, 0, 144, 20]"
        );
        assert_eq!(normalize(&valid), Some(valid.clone()));
        assert_eq!(normalize(&normalize(&valid).unwrap()), Some(valid));
        let with_layout = format!("{prefix}；screen=[0, 0, 1, 1]；mapped=[0, 0, 1, 1]；client=[0, 0, 2, 2]；layout=[0, 0, 2, 2]");
        assert_eq!(normalize(&with_layout), Some(with_layout.clone()));
        assert_eq!(normalize(&normalize(&with_layout).unwrap()), Some(with_layout.clone()));
        assert!(normalize(&format!("{with_layout} private sentinel")).is_none());
        for reason in REASONS {
            assert_eq!(
                normalize(&invalid(reason).message),
                Some(invalid(reason).message)
            );
        }
        for value in [
            "[0,0,0]",
            "[0,0,0,0,0]",
            "[0,0,0,2147483648]",
            "[0,0,0,\"private sentinel\"]",
            "[0,0,0,0] private sentinel",
        ] {
            let bad = format!("{prefix}；screen={value}；mapped=[0,0,1,1]；client=[0,0,1,1]");
            assert!(normalize(&bad).is_none());
        }
        assert!(normalize("窗口消息坐标检查拒绝：private sentinel").is_none());
        assert!(normalize(&format!("{prefix}；private sentinel")).is_none());
        assert!(!invalid("private sentinel").message.contains("sentinel"));
    }
}
