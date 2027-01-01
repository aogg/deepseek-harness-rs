//! 官方 dsh 0.4.0-rc.2 前端 `index.html` 结构化注入。
//!
//! 官方 rc.2 的浏览器插件依赖 Host 在页面里注入的全局变量，官方实现是各 Host 插件在
//! `webserver/index-inject` 事件上追加行（`packages/api/remote-access/src/index.ts`、
//! `packages/host/directory-picker-auto/src/index.ts`、`packages/client/ui-theme/src/index.ts`、
//! `packages/client/ui-settings-account/src/index.ts`）。Rust 宿主是单用户 owner 页面，
//! 这里按官方语义补齐这些行，否则依赖 `remoteAccess` 的官方插件（插件管理面板、
//! 设置面板、自动化任务等）永远不会挂载。

use serde_json::{json, Value};

/// 官方 `packages/api/remote-access/src/snapshot.ts`。
pub const REMOTE_ACCESS_SNAPSHOT_KEY: &str = "__DSH_REMOTE_ACCESS__";
/// 官方 `packages/host/directory-picker-auto/src/advertisement.ts`。
pub const DIRECTORY_PICKER_BACKEND_KEY: &str = "__DSH_DIRECTORY_PICKER_BACKEND__";
/// 官方 `packages/client/ui-settings-account/src/contact-config.ts`。
pub const CONTACT_CONFIG_GLOBAL: &str = "__DSH_CONTACT_CONFIG__";
/// 官方 `packages/client/ui-settings-models/src/onboarding-copy.ts`。
pub const WELCOME_NOTICE_VERSION: &str = "2026-09-28.1";
/// 官方 `contact-config.ts` 默认问卷地址。
pub const DEFAULT_CONTACT_FORM_URL: &str = "https://trtgsjkv6r.feishu.cn/share/base/form/shrcnlCoGElW7MQznGy9r3YYXcg?hide_uid=1&hide_device_info=1&hide_harness_version=1";

const LIGHT_BACKGROUND: &str = "#fff";
const DARK_BACKGROUND: &str = "#151517";
const DEFAULT_PREFERENCE: &str = "system";
const DEFAULT_TEXT_FONT_SIZE: f64 = 14.0;
const DEFAULT_CODE_FONT_SIZE: f64 = 11.0;
const DEFAULT_TERMINAL_FONT_SIZE: f64 = 13.0;

fn json_for_script(value: &Value) -> String {
    serde_json::to_string(value)
        .unwrap_or_else(|_| "null".to_string())
        .replace('<', "\\u003c")
}

fn escape_html_text(text: &str) -> String {
    text.replace('<', "\\u003c")
}

/// 官方 `boot-theme.ts` 的 `bootThemeStyle`：首屏绘制前给文档画布上色。
pub fn boot_theme_style(preference: &str) -> String {
    let light = format!(
        ":root{{color-scheme:light}}body{{background-color:{LIGHT_BACKGROUND};--dsh-boot-bg:{LIGHT_BACKGROUND}}}"
    );
    let dark = format!(
        ":root{{color-scheme:dark}}body{{background-color:{DARK_BACKGROUND};--dsh-boot-bg:{DARK_BACKGROUND}}}"
    );
    match preference {
        "light" => light,
        "dark" => dark,
        _ => format!(
            "{light}@media(prefers-color-scheme:dark){{{dark}}}"
        ),
    }
}

fn is_generic_family(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "serif"
            | "sans-serif"
            | "monospace"
            | "cursive"
            | "fantasy"
            | "system-ui"
            | "ui-serif"
            | "ui-sans-serif"
            | "ui-monospace"
            | "ui-rounded"
            | "emoji"
            | "math"
            | "fangsong"
            | "-apple-system"
            | "blinkmacsystemfont"
    )
}

/// 官方 `theme-settings.ts` 的 `normalizeFontFamily`：过滤危险字符、规范空白并给非通用族加引号。
pub fn normalize_font_family(value: &str) -> String {
    value
        .split(',')
        .map(|name| {
            let mut cleaned = String::new();
            let mut pending_space = false;
            for ch in name.chars() {
                if matches!(ch, '"' | '\'' | '\\' | '<' | '>' | '\u{7f}') || (ch as u32) <= 0x1f {
                    continue;
                }
                if ch.is_whitespace() {
                    pending_space = !cleaned.is_empty();
                    continue;
                }
                if pending_space {
                    cleaned.push(' ');
                    pending_space = false;
                }
                cleaned.push(ch);
            }
            cleaned
        })
        .filter(|name| !name.is_empty())
        .map(|name| {
            if is_generic_family(&name) {
                name
            } else {
                format!("\"{name}\"")
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// 官方 `boot-theme.ts` 的 `bootThemeBodyScript`。
pub fn boot_theme_body_script(
    preference: &str,
    text_font_size: f64,
    code_font_size: f64,
    terminal_font_size: f64,
    text_font_family: &str,
    code_font_family: &str,
    terminal_font_family: &str,
) -> String {
    let mut sizes = String::new();
    for (variable, size) in [
        ("--dsh-content-font-size", text_font_size),
        ("--dsh-code-font-size", code_font_size),
        ("--dsh-terminal-font-size", terminal_font_size),
    ] {
        sizes.push_str(&format!(
            "\n  document.body.style.setProperty({}, {})",
            json_for_script(&json!(variable)),
            json_for_script(&json!(format!("{}px", size))),
        ));
    }
    let mut families = String::new();
    for (variable, value) in [
        ("--dsh-font-family-text", text_font_family),
        ("--dsh-font-family-code", code_font_family),
        ("--dsh-font-family-terminal", terminal_font_family),
    ] {
        let list = normalize_font_family(value);
        if !list.is_empty() {
            families.push_str(&format!(
                "\n  document.body.style.setProperty({}, {})",
                json_for_script(&json!(variable)),
                json_for_script(&json!(list)),
            ));
        }
    }
    format!(
        "(() => {{\n  const preference = {}\n  const systemDark = preference === 'system'\n    && typeof matchMedia !== 'undefined'\n    && matchMedia('(prefers-color-scheme: dark)').matches\n  const dark = preference === 'dark' || systemDark\n  document.documentElement.dataset.dsThemeSource = preference\n  document.body.toggleAttribute('data-ds-dark-theme', dark){sizes}{families}\n}})()",
        json_for_script(&json!(preference)),
    )
}

/// 从 `ui-theme` 设置值里取官方主题注入所需字段（缺省值与官方 schema 一致）。
pub fn theme_settings(theme_settings_value: Option<&Value>) -> (String, f64, f64, f64, String, String, String) {
    let object = theme_settings_value.and_then(Value::as_object);
    let field = |name: &str| object.and_then(|map| map.get(name));
    let preference = field("preference")
        .and_then(Value::as_str)
        .filter(|value| matches!(*value, "light" | "dark" | "system"))
        .unwrap_or(DEFAULT_PREFERENCE)
        .to_string();
    let number = |name: &str, default: f64| {
        field(name).and_then(Value::as_f64).unwrap_or(default)
    };
    let string = |name: &str| {
        field(name)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    (
        preference,
        number("fontSize", DEFAULT_TEXT_FONT_SIZE),
        number("codeFontSize", DEFAULT_CODE_FONT_SIZE),
        number("terminalFontSize", DEFAULT_TERMINAL_FONT_SIZE),
        string("textFontFamily"),
        string("codeFontFamily"),
        string("terminalFontFamily"),
    )
}

/// 生成 rc.2 宿主页头注入的全局变量脚本（owner 权限基线、目录选择后端、账号公开配置）。
pub fn head_global_scripts(picker_kind: &str) -> String {
    let remote_access = json!({ "type": "baseline", "owner": true });
    let directory_picker = json!({ "kind": picker_kind });
    let contact_config = json!({
        "contactFormUrl": DEFAULT_CONTACT_FORM_URL,
        "contactSource": "",
    });
    format!(
        "<script>globalThis[{key}] = {value}</script><script>globalThis[{picker_key}] = {picker_value}</script><script>globalThis[{contact_key}] = {contact_value}</script>",
        key = json_for_script(&json!(REMOTE_ACCESS_SNAPSHOT_KEY)),
        value = json_for_script(&remote_access),
        picker_key = json_for_script(&json!(DIRECTORY_PICKER_BACKEND_KEY)),
        picker_value = json_for_script(&directory_picker),
        contact_key = json_for_script(&json!(CONTACT_CONFIG_GLOBAL)),
        contact_value = json_for_script(&contact_config),
    )
}

/// 把 rc.2 官方注入行（主题首屏样式与全局变量、文档画布脚本）写入服务返回的 index.html。
pub fn apply_index_injections(html: &str, picker_kind: &str, theme_settings_value: Option<&Value>) -> String {
    let (preference, text_size, code_size, terminal_size, text_family, code_family, terminal_family) =
        theme_settings(theme_settings_value);
    let style = escape_html_text(&boot_theme_style(&preference));
    let globals = head_global_scripts(picker_kind);
    let head_insertion = format!("<style>{style}</style>{globals}");
    let mut out = if let Some(head_end) = html.find("</head>") {
        format!("{}{}{}", &html[..head_end], head_insertion, &html[head_end..])
    } else {
        format!("{head_insertion}{html}")
    };
    let body_script = escape_html_text(&boot_theme_body_script(
        &preference,
        text_size,
        code_size,
        terminal_size,
        &text_family,
        &code_family,
        &terminal_family,
    ));
    let body_script_tag = format!("<script>{body_script}</script>");
    if let Some(body_open) = out.find("<body>") {
        let insert_at = body_open + "<body>".len();
        out.insert_str(insert_at, &body_script_tag);
    } else {
        out.push_str(&body_script_tag);
    }
    out
}

/// 把 `--skip-onboarding` 对应的官方 rc.2 引导完成标记写入 `settings.json`。
///
/// 官方 rc.2 前端不再读取 boot 载荷里的 `skipOnboarding`，只按官方设置项跳过首次引导：
/// `ui-settings-general.welcomeNoticeVersion`（预览版声明确认版本）与
/// `ui-settings-account.completion`（设备本地引导完成标记）。写入必须在 SettingsProvider
/// 加载设置文档前完成，已存在用户设置时保留其它字段。
pub fn seed_skip_onboarding_settings(path: &std::path::Path) -> Result<(), String> {
    let mut document = if path.exists() {
        let text = std::fs::read_to_string(path)
            .map_err(|error| format!("读取设置文件失败 {}: {error}", path.display()))?;
        if text.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str::<Value>(&text)
                .map_err(|error| format!("解析设置文件失败 {}: {error}", path.display()))?
        }
    } else {
        json!({})
    };
    let root = document
        .as_object_mut()
        .ok_or_else(|| "settings.json 顶层不是对象".to_string())?;
    let general = root
        .entry("ui-settings-general".to_string())
        .or_insert_with(|| json!({}));
    if let Some(general) = general.as_object_mut() {
        general.insert(
            "welcomeNoticeVersion".to_string(),
            json!(WELCOME_NOTICE_VERSION),
        );
    }
    let account = root
        .entry("ui-settings-account".to_string())
        .or_insert_with(|| json!({}));
    if let Some(account) = account.as_object_mut() {
        account.insert("step".to_string(), json!("done"));
        account.insert("completion".to_string(), json!("skipped"));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("创建设置目录失败 {}: {error}", parent.display()))?;
    }
    let text = serde_json::to_string_pretty(&document)
        .map_err(|error| format!("序列化设置失败: {error}"))?;
    std::fs::write(path, format!("{text}\n"))
        .map_err(|error| format!("写入设置文件失败 {}: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seed_skip_onboarding_preserves_existing_settings() {
        let dir = std::env::temp_dir().join(format!(
            "dsh-web-index-injections-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(&path, r#"{"ui-theme":{"preference":"dark"},"ui-settings-account":{"usage":"detailed"}}"#).unwrap();
        seed_skip_onboarding_settings(&path).unwrap();
        let doc: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(doc["ui-theme"]["preference"], "dark");
        assert_eq!(doc["ui-settings-general"]["welcomeNoticeVersion"], WELCOME_NOTICE_VERSION);
        assert_eq!(doc["ui-settings-account"]["usage"], "detailed");
        assert_eq!(doc["ui-settings-account"]["step"], "done");
        assert_eq!(doc["ui-settings-account"]["completion"], "skipped");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn owner_page_gets_remote_access_baseline_so_rc2_plugins_mount() {
        let html = apply_index_injections("<html><head></head><body><div id=\"root\"></div></body></html>", "browse", None);
        assert!(html.contains("globalThis[\"__DSH_REMOTE_ACCESS__\"]"));
        assert!(html.contains("\"owner\":true"));
        assert!(html.contains("\"type\":\"baseline\""));
        assert!(html.contains("globalThis[\"__DSH_DIRECTORY_PICKER_BACKEND__\"]"));
        assert!(html.contains("\"kind\":\"browse\""));
        assert!(html.contains("globalThis[\"__DSH_CONTACT_CONFIG__\"]"));
    }

    #[test]
    fn theme_settings_are_embedded_like_official_boot_rows() {
        let theme = json!({
            "preference": "dark",
            "fontSize": 16,
            "codeFontSize": 12,
            "terminalFontSize": 15,
            "textFontFamily": "PingFang SC, sans-serif",
            "codeFontFamily": "",
            "terminalFontFamily": ""
        });
        let html = apply_index_injections("<html><head></head><body></body></html>", "native", Some(&theme));
        assert!(html.contains("body{background-color:#151517;--dsh-boot-bg:#151517}"));
        assert!(html.contains("globalThis[\"__DSH_DIRECTORY_PICKER_BACKEND__\"]"));
        assert!(html.contains("\"kind\":\"native\""));
        assert!(html.contains("const preference = \"dark\""));
        assert!(html.contains("document.body.style.setProperty(\"--dsh-content-font-size\", \"16px\")"));
        assert!(html.contains("document.body.style.setProperty(\"--dsh-font-family-text\", \"\\\"PingFang SC\\\", sans-serif\")"));
    }

    #[test]
    fn theme_defaults_to_system_when_settings_missing() {
        let (preference, text, code, terminal, _, _, _) = theme_settings(None);
        assert_eq!(preference, "system");
        assert_eq!((text, code, terminal), (14.0, 11.0, 13.0));
    }
}
