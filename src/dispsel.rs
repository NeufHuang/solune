//! 首选屏幕选择与序列化（纯逻辑，与 DRM 无关，便于在不启用 `kms` feature 时单测）。
//!
//! `kms` 后端把 DRM 连接器的 `Interface::as_str()` 与 `interface_id()` 喂给这里，
//! 由这里决定「自动/指定」下的候选顺序，并把屏幕列表序列化成设置页要用的 JSON。

/// 一块可用于输出的屏幕。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Screen {
    /// 连接器标识，形如 `eDP-1` / `HDMI-A-1`（与 `/sys/class/drm/cardN-<id>` 一致）。
    pub id: String,
    /// 展示名：`内置屏 eDP-1` / `外接屏 HDMI-A-1`。
    pub name: String,
    /// 原生分辨率 `WxH`（仅用于展示）。
    pub native: String,
    /// 是否内置面板（eDP/LVDS/DSI/DPI）。
    pub built_in: bool,
}

/// 接口名是否为内置面板。入参取 `drm` 的 `Interface::as_str()`。
pub fn is_built_in_iface(iface: &str) -> bool {
    matches!(iface, "eDP" | "LVDS" | "DSI" | "DPI")
}

/// 由接口名与序号构造连接器标识。
pub fn screen_id(iface: &str, idx: u32) -> String {
    format!("{iface}-{idx}")
}

/// 展示名。
pub fn screen_label(built_in: bool, id: &str) -> String {
    format!("{} {}", if built_in { "内置屏" } else { "外接屏" }, id)
}

/// 选择顺序。
/// - `want` 非空：只返回精确匹配 `want` 的下标（找不到则为空，交由上层报错/回退）。
/// - `want` 为空（自动）：内置屏优先，其后按枚举顺序，保证既有「第一个 connected」行为在只有外接屏时不变。
pub fn pick_order(screens: &[(bool, &str)], want: &str) -> Vec<usize> {
    if !want.is_empty() {
        return screens
            .iter()
            .enumerate()
            .filter(|(_, (_, id))| *id == want)
            .map(|(i, _)| i)
            .collect();
    }
    let mut built: Vec<usize> = screens
        .iter()
        .enumerate()
        .filter(|(_, (b, _))| *b)
        .map(|(i, _)| i)
        .collect();
    let mut rest: Vec<usize> = screens
        .iter()
        .enumerate()
        .filter(|(_, (b, _))| !*b)
        .map(|(i, _)| i)
        .collect();
    built.append(&mut rest);
    built
}

/// JSON 字符串转义（仅处理会被我们生成的字段触发的字符）。
fn jesc(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    for ch in s.chars() {
        match ch {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o
}

/// 把任意字符串编码成 JSON 字符串字面量（含引号）。chosen/id 等虽为安全 ASCII，仍统一转义。
pub fn json_str(s: &str) -> String {
    format!("\"{}\"", jesc(s))
}

/// 把屏幕列表序列化成设置页 `display.screens` 需要的 JSON 数组；`current` 标记当前选中的屏幕。
pub fn screens_json(screens: &[Screen], chosen: &str) -> String {
    let items: Vec<String> = screens
        .iter()
        .map(|s| {
            format!(
                "{{\"id\":\"{}\",\"name\":\"{}\",\"native\":\"{}\",\"built_in\":{},\"current\":{}}}",
                jesc(&s.id),
                jesc(&s.name),
                jesc(&s.native),
                s.built_in,
                s.id == chosen
            )
        })
        .collect();
    format!("[{}]", items.join(","))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_iface_classification() {
        for i in ["eDP", "LVDS", "DSI", "DPI"] {
            assert!(is_built_in_iface(i), "{i} 应判为内置");
        }
        for i in ["HDMI-A", "HDMI-B", "DP", "VGA", "DVI-D", "Unknown"] {
            assert!(!is_built_in_iface(i), "{i} 应判为外接");
        }
    }

    #[test]
    fn screen_id_matches_kernel_naming() {
        assert_eq!(screen_id("eDP", 1), "eDP-1");
        assert_eq!(screen_id("HDMI-A", 1), "HDMI-A-1");
        assert_eq!(screen_id("DP", 2), "DP-2");
        assert_eq!(screen_label(true, "eDP-1"), "内置屏 eDP-1");
        assert_eq!(screen_label(false, "HDMI-A-1"), "外接屏 HDMI-A-1");
    }

    #[test]
    fn auto_order_prefers_built_in_then_enumeration() {
        // 外接在前、内置在后：自动应把内置排到最前
        let s = [(false, "HDMI-A-1"), (true, "eDP-1"), (false, "DP-1")];
        assert_eq!(pick_order(&s, ""), vec![1, 0, 2]);
        // 全外接：保持枚举顺序（等价旧的“第一个 connected”）
        let ext = [(false, "DP-1"), (false, "HDMI-A-1")];
        assert_eq!(pick_order(&ext, ""), vec![0, 1]);
    }

    #[test]
    fn explicit_pick_matches_only_requested() {
        let s = [(true, "eDP-1"), (false, "HDMI-A-1")];
        assert_eq!(pick_order(&s, "HDMI-A-1"), vec![1]);
        assert_eq!(pick_order(&s, "eDP-1"), vec![0]);
        // 指定了不存在的屏幕：返回空，交由上层回退/报错
        assert_eq!(pick_order(&s, "VGA-1"), Vec::<usize>::new());
    }

    #[test]
    fn screens_json_marks_current_and_escapes() {
        let screens = vec![
            Screen { id: "eDP-1".into(), name: "内置屏 eDP-1".into(), native: "1366x768".into(), built_in: true },
            Screen { id: "HDMI-A-1".into(), name: "外接屏 \"TV\"".into(), native: "1920x1080".into(), built_in: false },
        ];
        let j = screens_json(&screens, "HDMI-A-1");
        assert!(j.starts_with('[') && j.ends_with(']'));
        assert!(j.contains("\"id\":\"eDP-1\""));
        assert!(j.contains("\"current\":false"), "{j}");
        assert!(j.contains("\"id\":\"HDMI-A-1\""));
        assert!(j.contains("\"current\":true"), "{j}");
        assert!(j.contains("\\\"TV\\\""), "引号应转义: {j}");
        assert!(j.contains("\"built_in\":true"));
        // 空列表
        assert_eq!(screens_json(&[], ""), "[]");
    }
}
