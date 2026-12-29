//! JS asset root (`JS_ROOT`) resolution for the Web frontend and bundled plugins.
//!
//! The JavaScript side lives in the standalone `deepseek-harness-rs-js` repository.
//! dsh-rs consumes a directory that contains:
//!
//! ```text
//! JS_ROOT/
//!   dist/web/index.html            # 新布局（rs-js 编译产物统一放 dist/）；旧布局 web/dist 仍兼容
//!   dist/web/plugins/manifest.json
//!   dist/web/plugins/*.js
//!   plugins/<pkg>/package.json
//!   runtime-js/runner.cjs
//!   runtime-js/computer-js.cjs
//!   runtime-js/acorn.cjs
//!   runtime-js/browser-video.js
//! ```
//!
//! Resolution order (first configured layer wins):
//! 1. CLI `--js-dir <dir>` / `--js-url <url>` (+ optional `--js-sha256`)
//! 2. Environment `DSH_JS_DIR` / `DSH_JS_URL` (+ `DSH_JS_SHA256`)
//! 3. `$DSH_HOME/settings.json` `jsBundle: { dir, url, sha256 }`
//! 4. Executable-adjacent directory (legacy installs keep `web/dist` + `plugins` beside the binary)
//!
//! Local directories are used in place (no copy, no archive required). Network
//! URLs are only accepted over `https://` (loopback `http://` is allowed for
//! local tests), downloaded once, checked against the optional sha256, and
//! unpacked into `$DSH_HOME/cache/js-bundles/<key>/`. Bundles may carry one
//! optional top-level directory (`dsh-js-bundle-v<version>/`), which is stripped.

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use sha2::{Digest, Sha256};

const MAX_BUNDLE_BYTES: u64 = 256 * 1024 * 1024;

/// CLI-provided JS source flags. All fields are optional and mutually exclusive
/// per layer (`dir` and `url` together are rejected).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JsSourceRequest {
    pub dir: Option<String>,
    pub url: Option<String>,
    pub sha256: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum JsLocation {
    Dir(PathBuf),
    Url { url: String, sha256: Option<String> },
}

fn non_empty(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn layer_location(
    origin: &str,
    dir: Option<String>,
    url: Option<String>,
    sha256: Option<String>,
) -> Result<Option<JsLocation>, String> {
    let dir = non_empty(dir);
    let url = non_empty(url);
    let sha256 = non_empty(sha256);
    match (dir, url) {
        (Some(_), Some(_)) => Err(format!(
            "{origin}: js dir 与 url 只能指定一个（不要同时设置目录和网络地址）"
        )),
        (Some(dir), None) => {
            if sha256.is_some() {
                return Err(format!("{origin}: js sha256 只能与 js url 一起使用"));
            }
            Ok(Some(JsLocation::Dir(PathBuf::from(dir))))
        }
        (None, Some(url)) => Ok(Some(JsLocation::Url { url, sha256 })),
        (None, None) => {
            if sha256.is_some() {
                return Err(format!("{origin}: js sha256 只能与 js url 一起使用"));
            }
            Ok(None)
        }
    }
}

fn settings_location(home: &Path) -> Result<Option<JsLocation>, String> {
    let path = home.join("settings.json");
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("读取 {} 失败: {error}", path.display())),
    };
    let value: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|error| format!("解析 {} 失败: {error}", path.display()))?;
    let Some(bundle) = value.get("jsBundle") else {
        return Ok(None);
    };
    let object = bundle
        .as_object()
        .ok_or_else(|| "settings.json 的 jsBundle 必须是对象 { dir | url, sha256 }".to_string())?;
    let string = |key: &str| -> Result<Option<String>, String> {
        match object.get(key) {
            None | Some(serde_json::Value::Null) => Ok(None),
            Some(serde_json::Value::String(value)) => Ok(Some(value.clone())),
            Some(_) => Err(format!("settings.json 的 jsBundle.{key} 必须是字符串")),
        }
    };
    layer_location(
        "settings.json jsBundle",
        string("dir")?,
        string("url")?,
        string("sha256")?,
    )
}

fn select_location(
    cli: &JsSourceRequest,
    home: &Path,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<Option<JsLocation>, String> {
    if let Some(location) = layer_location(
        "命令行 --js-dir/--js-url",
        cli.dir.clone(),
        cli.url.clone(),
        cli.sha256.clone(),
    )? {
        return Ok(Some(location));
    }
    if let Some(location) = layer_location(
        "环境变量 DSH_JS_DIR/DSH_JS_URL",
        env("DSH_JS_DIR"),
        env("DSH_JS_URL"),
        env("DSH_JS_SHA256"),
    )? {
        return Ok(Some(location));
    }
    if let Some(location) = settings_location(home)? {
        return Ok(Some(location));
    }
    Ok(None)
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn sha256_file_hex(path: &Path) -> Result<String, String> {
    let mut file = std::fs::File::open(path)
        .map_err(|error| format!("读取 {} 失败: {error}", path.display()))?;
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        use std::io::Read;
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("读取 {} 失败: {error}", path.display()))?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    Ok(hex(&digest.finalize()))
}

fn verify_bundle_manifest(root: &Path) -> Result<(), String> {
    let path = root.join("manifest.json");
    if !path.is_file() {
        return Ok(());
    }
    let bytes = std::fs::read(&path)
        .map_err(|error| format!("读取 bundle manifest 失败 {}: {error}", path.display()))?;
    let value: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|error| format!("解析 bundle manifest 失败 {}: {error}", path.display()))?;
    if let Some(schema) = value
        .get("schemaVersion")
        .and_then(serde_json::Value::as_u64)
    {
        if schema != 1 {
            return Err(format!(
                "不支持的 JS bundle manifest schemaVersion: {schema}"
            ));
        }
    }
    let Some(files) = value.get("files").and_then(serde_json::Value::as_object) else {
        return Ok(());
    };
    for (relative, expected) in files {
        let relative_path = Path::new(relative);
        if relative_path.is_absolute()
            || relative_path
                .components()
                .any(|component| !matches!(component, Component::Normal(_)))
        {
            return Err(format!("JS bundle manifest 含非法路径: {relative}"));
        }
        let expected = expected
            .as_str()
            .ok_or_else(|| format!("JS bundle manifest 摘要不是字符串: {relative}"))?;
        let target = root.join(relative_path);
        let actual = sha256_file_hex(&target)
            .map_err(|_| format!("JS bundle 缺少清单中的文件: {relative}"))?;
        if !actual.eq_ignore_ascii_case(expected) {
            return Err(format!(
                "JS bundle 文件摘要不匹配: {relative}（期望 {expected}，实际 {actual}）"
            ));
        }
    }
    Ok(())
}

/// 前端成品目录相对 JS_ROOT 的新布局：rs-js 把所有编译产物统一放进 `dist/`，每个一个目录，
/// 前端成品固定在 `dist/web`（`index.html`、`assets/`、`plugins/`）。
pub const WEB_DIST_DIR: &str = "dist/web";
/// 旧布局（历史 JS 目录 / 旧 bundle / 可执行文件邻接目录）：前端成品在 `web/dist`。
pub const LEGACY_WEB_DIST_DIR: &str = "web/dist";

/// 定位 JS_ROOT 下的前端成品目录：优先新布局 `dist/web`（同时含 index.html 与
/// plugins/manifest.json），否则回退旧布局 `web/dist`（由调用方校验存在性）。
pub fn web_dist_dir(root: &Path) -> PathBuf {
    let candidate = root.join(WEB_DIST_DIR);
    if candidate.join("index.html").is_file() && candidate.join("plugins/manifest.json").is_file() {
        return candidate;
    }
    root.join(LEGACY_WEB_DIST_DIR)
}

/// JS_ROOT 下是否存在任一布局的前端成品（index.html + plugins/manifest.json）。
fn has_web_dist(root: &Path) -> bool {
    let dist = web_dist_dir(root);
    dist.join("index.html").is_file() && dist.join("plugins/manifest.json").is_file()
}

/// Validate a `JS_ROOT` directory: required Web shell + plugin manifest exist.
pub fn validate_root(root: &Path) -> Result<PathBuf, String> {
    let canonical = std::fs::canonicalize(root)
        .map_err(|error| format!("JS 目录不可用 {}: {error}", root.display()))?;
    if !canonical.is_dir() {
        return Err(format!("JS 路径不是目录: {}", canonical.display()));
    }
    let web_dist = web_dist_dir(&canonical);
    let index = web_dist.join("index.html");
    if !index.is_file() {
        return Err(format!(
            "JS 根目录 {} 缺少 {WEB_DIST_DIR}/index.html（兼容旧布局 {LEGACY_WEB_DIST_DIR}/index.html；应指向 deepseek-harness-rs-js 仓库根目录或 bundle 解压目录）",
            canonical.display()
        ));
    }
    let manifest = web_dist.join("plugins/manifest.json");
    if !manifest.is_file() {
        return Err(format!(
            "JS 根目录 {} 缺少 {WEB_DIST_DIR}/plugins/manifest.json（兼容旧布局 {LEGACY_WEB_DIST_DIR}/plugins/manifest.json）",
            canonical.display()
        ));
    }
    for relative in RUNTIME_JS_REQUIRED {
        let script = canonical.join(relative);
        if !script.is_file() {
            return Err(format!(
                "JS 根目录 {} 缺少 {relative}（runtime-js 应由 deepseek-harness-rs-js 提供；旧版 JS 目录请更新到含 runtime-js/ 的版本）",
                canonical.display()
            ));
        }
    }
    verify_bundle_manifest(&canonical)?;
    Ok(canonical)
}

/// Runtime kernel scripts owned by the JS asset repository (`runtime-js/`).
pub const RUNTIME_JS_REQUIRED: [&str; 4] = [
    "runtime-js/runner.cjs",
    "runtime-js/computer-js.cjs",
    "runtime-js/acorn.cjs",
    "runtime-js/browser-video.js",
];

fn missing_js_message() -> String {
    "未配置 JS 资源（Web 前端与内置插件）。请指定以下任一方式:\n  \
     --js-dir <本地目录> 或 --js-url <https://.../dsh-js-bundle-v<version>.tar.gz> [--js-sha256 <hex>]\n  \
     环境变量 DSH_JS_DIR 或 DSH_JS_URL（可配 DSH_JS_SHA256）\n  \
     $DSH_HOME/settings.json 的 jsBundle: { \"dir\": \"...\" } 或 { \"url\": \"...\", \"sha256\": \"...\" }\n  \
     或把包含 dist/web（旧版为 web/dist）与 plugins 的 JS 目录放在可执行文件旁（旧安装布局）。"
        .to_string()
}

pub fn missing_js_error() -> String {
    missing_js_message()
}

/// Default `JS_ROOT`: the `DSH_JS_DIR` environment variable (the same source
/// [`resolve_optional`] honors), then the executable-adjacent legacy layout,
/// then (debug builds) the test fixture shipped with `dsh-host`.
///
/// Directory locations are validated by the caller; a configured but broken
/// `DSH_JS_DIR` surfaces its own error there instead of silently falling back.
pub fn default_js_root() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("DSH_JS_DIR") {
        let dir = PathBuf::from(dir);
        if has_web_dist(&dir) {
            return Some(dir);
        }
    }
    if let Some(parent) = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf))
    {
        if has_web_dist(&parent) {
            return Some(parent);
        }
    }
    #[cfg(debug_assertions)]
    {
        if let Some(root) = debug_fixture_js_root() {
            return Some(root);
        }
    }
    None
}

/// Debug/test-only JS root. This repository tracks no JavaScript, while the
/// bundled fixture only carries the minimal HTML/manifest shell. The missing
/// `runtime-js/` scripts are materialized as placeholders in a temp directory
/// so Host composition tests can validate a root; real runtime scripts are
/// always supplied by the JS asset repository (`DSH_JS_DIR` / `--js-dir`).
#[cfg(debug_assertions)]
fn copy_fixture_tree(source: &Path, destination: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(destination)?;
    let Ok(entries) = std::fs::read_dir(source) else {
        return Ok(());
    };
    for entry in entries {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_fixture_tree(&entry.path(), &destination.join(entry.file_name()))?;
        } else if kind.is_file() && entry.file_name() != ".keep" {
            let target = destination.join(entry.file_name());
            if !target.is_file() {
                std::fs::copy(entry.path(), target)?;
            }
        }
    }
    Ok(())
}

#[cfg(debug_assertions)]
fn debug_fixture_js_root() -> Option<PathBuf> {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/js-root");
    if !(fixture.join("web/dist/index.html").is_file()
        && fixture.join("web/dist/plugins/manifest.json").is_file())
    {
        return None;
    }
    let temp = std::env::temp_dir().join(format!(
        "dsh-host-js-root-fixture-{:x}",
        Sha256::digest(fixture.to_string_lossy().as_bytes())[..8]
            .iter()
            .fold(0u64, |acc, byte| (acc << 8) | u64::from(*byte))
    ));
    let target = temp.join("web/dist/plugins");
    std::fs::create_dir_all(&target).ok()?;
    std::fs::create_dir_all(temp.join("runtime-js")).ok()?;
    for relative in ["web/dist/index.html", "web/dist/plugins/manifest.json"] {
        let destination = temp.join(relative);
        if !destination.is_file() {
            std::fs::copy(fixture.join(relative), &destination).ok()?;
        }
    }
    // 内置可选插件（dsh-schedule / dsh-time-context / dsh-auto-review）随
    // `plugins/` 物化到 profile，测试夹具同样需要提供它们的包壳。
    copy_fixture_tree(&fixture.join("plugins"), &temp.join("plugins")).ok()?;
    for relative in RUNTIME_JS_REQUIRED {
        let destination = temp.join(relative);
        if !destination.is_file() {
            std::fs::write(
                &destination,
                "// placeholder for debug/test Host composition; real script lives in deepseek-harness-rs-js runtime-js/\n",
            )
            .ok()?;
        }
    }
    Some(temp)
}

fn allowed_url(url: &reqwest::Url) -> Result<(), String> {
    match url.scheme() {
        "https" => Ok(()),
        "http" => {
            let host = url.host_str().unwrap_or_default();
            if matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]") {
                Ok(())
            } else {
                Err(format!(
                    "JS bundle 地址必须使用 https://（http 仅允许本机回环地址用于测试），收到 {host}"
                ))
            }
        }
        other => Err(format!(
            "JS bundle 地址只支持 https://（或本机 http:// 测试），收到协议 {other}"
        )),
    }
}

fn unpack_bundle(bytes: &[u8], dest: &Path) -> Result<(), String> {
    use std::io::Read;

    let decoder = flate2::read::GzDecoder::new(bytes);
    let mut archive = tar::Archive::new(decoder);
    let entries = archive
        .entries()
        .map_err(|error| format!("读取 JS bundle 归档失败: {error}"))?;
    let mut collected: Vec<(PathBuf, Option<Vec<u8>>)> = Vec::new();
    for entry in entries {
        let mut entry = entry.map_err(|error| format!("读取 JS bundle 条目失败: {error}"))?;
        let kind = entry.header().entry_type();
        if kind.is_symlink() || kind.is_hard_link() {
            return Err("JS bundle 不允许包含符号链接或硬链接".to_string());
        }
        if !kind.is_file() && !kind.is_dir() {
            return Err("JS bundle 包含不支持的条目类型".to_string());
        }
        let path = entry
            .path()
            .map_err(|error| format!("JS bundle 条目路径无效: {error}"))?
            .into_owned();
        if path.is_absolute()
            || path
                .components()
                .any(|component| !matches!(component, Component::Normal(_) | Component::CurDir))
        {
            return Err(format!("JS bundle 条目路径越界: {}", path.display()));
        }
        let normalized: PathBuf = path
            .components()
            .filter_map(|component| match component {
                Component::Normal(part) => Some(part),
                _ => None,
            })
            .collect();
        if normalized.as_os_str().is_empty() {
            continue;
        }
        if kind.is_dir() {
            collected.push((normalized, None));
        } else {
            let declared = entry.header().size().unwrap_or(0);
            if declared > MAX_BUNDLE_BYTES {
                return Err("JS bundle 单文件超过大小上限".to_string());
            }
            let mut data = Vec::with_capacity(declared as usize);
            entry
                .read_to_end(&mut data)
                .map_err(|error| format!("读取 JS bundle 文件失败: {error}"))?;
            collected.push((normalized, Some(data)));
        }
    }
    if collected.is_empty() {
        return Err("JS bundle 是空的".to_string());
    }
    // Format B: one optional top-level directory (`dsh-js-bundle-v.../`).
    let mut wrapper: Option<OsString> = None;
    let mut single_root = true;
    for (path, _) in &collected {
        match path.components().next() {
            Some(Component::Normal(first)) => match &wrapper {
                None => wrapper = Some(first.to_os_string()),
                Some(existing) if *existing == first => {}
                Some(_) => single_root = false,
            },
            _ => single_root = false,
        }
    }
    let strip = single_root
        .then(|| wrapper.clone())
        .flatten()
        .filter(|name| {
            let text = name.to_string_lossy();
            text.starts_with("dsh-js-bundle")
                || collected
                    .iter()
                    .any(|(path, _)| path == &Path::new(name).join("manifest.json"))
        });

    let mut seen_files = 0usize;
    for (path, data) in collected {
        let relative: PathBuf = match (&strip, path.components().next()) {
            (Some(strip_name), Some(Component::Normal(first)))
                if first == strip_name.as_os_str() =>
            {
                path.components()
                    .skip(1)
                    .filter_map(|component| match component {
                        Component::Normal(part) => Some(part),
                        _ => None,
                    })
                    .collect()
            }
            _ => path.clone(),
        };
        if relative.as_os_str().is_empty() {
            continue;
        }
        let target = dest.join(&relative);
        match data {
            None => {
                std::fs::create_dir_all(&target).map_err(|error| {
                    format!("创建 bundle 目录 {} 失败: {error}", target.display())
                })?;
            }
            Some(bytes) => {
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent).map_err(|error| {
                        format!("创建 bundle 目录 {} 失败: {error}", parent.display())
                    })?;
                }
                std::fs::write(&target, bytes).map_err(|error| {
                    format!("写入 bundle 文件 {} 失败: {error}", target.display())
                })?;
                seen_files += 1;
            }
        }
    }
    if seen_files == 0 {
        return Err("JS bundle 中没有文件".to_string());
    }
    Ok(())
}

async fn fetch_bundle(url: &str, sha256: Option<&str>, home: &Path) -> Result<PathBuf, String> {
    let parsed =
        reqwest::Url::parse(url).map_err(|error| format!("JS bundle 地址无效: {error}"))?;
    allowed_url(&parsed)?;
    let expected_sha = match sha256 {
        Some(value) => {
            let value = value.trim().to_ascii_lowercase();
            if value.len() != 64 || !value.chars().all(|c| c.is_ascii_hexdigit()) {
                return Err("--js-sha256/DSH_JS_SHA256/settings jsBundle.sha256 必须是 64 位十六进制 sha256".to_string());
            }
            Some(value)
        }
        None => None,
    };
    let cache_root = home.join("cache").join("js-bundles");
    std::fs::create_dir_all(&cache_root).map_err(|error| {
        format!(
            "创建 JS bundle 缓存目录 {} 失败: {error}",
            cache_root.display()
        )
    })?;
    let key = match &expected_sha {
        Some(sha) => sha.clone(),
        None => sha256_hex(url.as_bytes()),
    };
    let cache_dir = cache_root.join(&key);
    if has_web_dist(&cache_dir) {
        return validate_root(&cache_dir);
    }

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(120))
        .build()
        .map_err(|error| format!("初始化 HTTP 客户端失败: {error}"))?;
    let response = client
        .get(parsed.clone())
        .send()
        .await
        .map_err(|error| format!("下载 JS bundle 失败 {url}: {error}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "下载 JS bundle 失败 {url}: HTTP {}",
            response.status()
        ));
    }
    if let Some(length) = response.content_length() {
        if length > MAX_BUNDLE_BYTES {
            return Err(format!("JS bundle 过大: {length} 字节"));
        }
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|error| format!("读取 JS bundle 内容失败 {url}: {error}"))?;
    if bytes.len() as u64 > MAX_BUNDLE_BYTES {
        return Err("JS bundle 超过大小上限".to_string());
    }
    let actual_sha = sha256_hex(&bytes);
    if let Some(expected) = &expected_sha {
        if !actual_sha.eq_ignore_ascii_case(expected) {
            return Err(format!(
                "JS bundle sha256 校验失败: 期望 {expected}，实际 {actual_sha}"
            ));
        }
    }

    let temp = cache_root.join(format!(".unpack-{}.tmp", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&temp).map_err(|error| format!("创建临时解压目录失败: {error}"))?;
    let unpack_result = unpack_bundle(&bytes, &temp).and_then(|_| validate_root(&temp));
    match unpack_result {
        Ok(_) => {}
        Err(error) => {
            let _ = std::fs::remove_dir_all(&temp);
            return Err(error);
        }
    }
    if cache_dir.exists() {
        let _ = std::fs::remove_dir_all(&temp);
    } else {
        std::fs::rename(&temp, &cache_dir).map_err(|error| {
            let _ = std::fs::remove_dir_all(&temp);
            format!("写入 JS bundle 缓存 {} 失败: {error}", cache_dir.display())
        })?;
    }
    let marker = cache_dir.join(".bundle-source.json");
    let _ = std::fs::write(
        &marker,
        serde_json::to_vec_pretty(&serde_json::json!({
            "url": url,
            "sha256": actual_sha,
        }))
        .unwrap_or_default(),
    );
    validate_root(&cache_dir)
}

/// Resolve the `JS_ROOT` path from CLI flags, environment, settings, or the
/// executable-adjacent default. Network sources are downloaded and cached
/// under `$DSH_HOME/cache/js-bundles/`.
pub async fn resolve(
    cli: &JsSourceRequest,
    home: &Path,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<PathBuf, String> {
    resolve_optional(cli, home, env)
        .await?
        .ok_or_else(missing_js_message)
}

/// Like [`resolve`], but returns `Ok(None)` when no JS source is configured
/// at all. Non-Web surfaces (headless/ACP/SDK/dsh-host) use this to keep
/// running as a pure Rust backend without any JS assets.
pub async fn resolve_optional(
    cli: &JsSourceRequest,
    home: &Path,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<Option<PathBuf>, String> {
    match select_location(cli, home, env)? {
        Some(JsLocation::Dir(dir)) => validate_root(&dir).map(Some),
        Some(JsLocation::Url { url, sha256 }) => {
            fetch_bundle(&url, sha256.as_deref(), home).await.map(Some)
        }
        None => match default_js_root() {
            Some(root) => validate_root(&root).map(Some),
            None => Ok(None),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_env(_: &str) -> Option<String> {
        None
    }

    fn fixture_root() -> PathBuf {
        let root = std::env::temp_dir().join(format!("dsh-js-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("web/dist/plugins")).unwrap();
        std::fs::create_dir_all(root.join("plugins")).unwrap();
        std::fs::write(root.join("web/dist/index.html"), "<html></html>").unwrap();
        std::fs::write(
            root.join("web/dist/plugins/manifest.json"),
            r#"{"rev":"test","entries":[]}"#,
        )
        .unwrap();
        std::fs::create_dir_all(root.join("runtime-js")).unwrap();
        for relative in RUNTIME_JS_REQUIRED {
            std::fs::write(root.join(relative), "// fixture runtime script").unwrap();
        }
        root
    }

    #[tokio::test]
    async fn local_directory_is_used_in_place_without_archive() {
        let root = fixture_root();
        let resolved = resolve(
            &JsSourceRequest {
                dir: Some(root.to_string_lossy().into_owned()),
                ..Default::default()
            },
            Path::new("/nonexistent-home"),
            &no_env,
        )
        .await
        .unwrap();
        assert_eq!(resolved, root.canonicalize().unwrap());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cli_dir_and_url_are_mutually_exclusive() {
        let error = select_location(
            &JsSourceRequest {
                dir: Some("/tmp/a".into()),
                url: Some("https://example.com/a.tgz".into()),
                sha256: None,
            },
            Path::new("/tmp"),
            &no_env,
        )
        .unwrap_err();
        assert!(error.contains("只能指定一个"), "{error}");
    }

    #[test]
    fn settings_js_bundle_is_read_after_cli_and_env() {
        let home = std::env::temp_dir().join(format!("dsh-js-home-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            home.join("settings.json"),
            r#"{"other":1,"jsBundle":{"dir":"/tmp/from-settings"}}"#,
        )
        .unwrap();
        let selected = select_location(&JsSourceRequest::default(), &home, &no_env)
            .unwrap()
            .unwrap();
        assert_eq!(
            selected,
            JsLocation::Dir(PathBuf::from("/tmp/from-settings"))
        );
        let env_selected = select_location(&JsSourceRequest::default(), &home, &|key| {
            (key == "DSH_JS_URL").then(|| "https://example.com/b.tar.gz".to_string())
        })
        .unwrap()
        .unwrap();
        assert!(matches!(env_selected, JsLocation::Url { .. }));
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn missing_bundle_parts_fail_closed() {
        let root = std::env::temp_dir().join(format!("dsh-js-bad-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let error = validate_root(&root).unwrap_err();
        assert!(error.contains("web/dist/index.html"), "{error}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn http_urls_are_restricted_to_https_or_loopback() {
        assert!(allowed_url(&reqwest::Url::parse("https://example.com/a.tgz").unwrap()).is_ok());
        assert!(allowed_url(&reqwest::Url::parse("http://127.0.0.1:8080/a.tgz").unwrap()).is_ok());
        assert!(allowed_url(&reqwest::Url::parse("http://example.com/a.tgz").unwrap()).is_err());
        assert!(allowed_url(&reqwest::Url::parse("file:///tmp/a.tgz").unwrap()).is_err());
    }

    #[test]
    fn format_b_wrapper_is_stripped_and_extra_root_kept() {
        let root = fixture_root();
        let index_sha = sha256_hex(b"<html>ok</html>");
        let manifest =
            format!(r#"{{"schemaVersion":1,"files":{{"web/dist/index.html":"{index_sha}"}}}}"#);
        let mut tar_bytes = Vec::new();
        {
            let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            let mut builder = tar::Builder::new(encoder);
            let mut append = |name: &str, data: &[u8]| {
                let mut header = tar::Header::new_gnu();
                header.set_size(data.len() as u64);
                header.set_mode(0o644);
                header.set_cksum();
                builder.append_data(&mut header, name, data).unwrap();
            };
            append("dsh-js-bundle-v9/manifest.json", manifest.as_bytes());
            append("dsh-js-bundle-v9/web/dist/index.html", b"<html>ok</html>");
            append(
                "dsh-js-bundle-v9/web/dist/plugins/manifest.json",
                b"{\"rev\":\"test\",\"entries\":[]}",
            );
            append("dsh-js-bundle-v9/plugins/.keep", b"");
            for relative in RUNTIME_JS_REQUIRED {
                append(
                    &format!("dsh-js-bundle-v9/{relative}"),
                    b"// bundle runtime script",
                );
            }
            tar_bytes.extend(builder.into_inner().unwrap().finish().unwrap());
        }
        let dest = root.join("unpacked");
        std::fs::create_dir_all(&dest).unwrap();
        unpack_bundle(&tar_bytes, &dest).unwrap();
        let validated = validate_root(&dest).unwrap();
        assert!(validated.join("web/dist/index.html").is_file());
        assert!(validated.join("manifest.json").is_file());
        assert!(!validated.join("dsh-js-bundle-v9").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    fn fixture_root_dist_web() -> PathBuf {
        let root = std::env::temp_dir().join(format!("dsh-js-distweb-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("dist/web/plugins")).unwrap();
        std::fs::write(root.join("dist/web/index.html"), "<html></html>").unwrap();
        std::fs::write(
            root.join("dist/web/plugins/manifest.json"),
            r#"{"rev":"test","entries":[]}"#,
        )
        .unwrap();
        std::fs::create_dir_all(root.join("runtime-js")).unwrap();
        for relative in RUNTIME_JS_REQUIRED {
            std::fs::write(root.join(relative), "// fixture runtime script").unwrap();
        }
        root
    }

    #[test]
    fn dist_web_frontend_layout_is_accepted() {
        // Given(前提条件): JS_ROOT 只有新布局 dist/web（index.html + plugins/manifest.json + runtime-js）
        // When(触发动作): validate_root 校验根目录并定位前端成品目录
        // Then(预期结果): 校验通过，前端成品目录解析为 dist/web
        let root = fixture_root_dist_web();
        assert_eq!(web_dist_dir(&root), root.join("dist/web"));
        let validated = validate_root(&root).unwrap();
        assert_eq!(validated, root.canonicalize().unwrap());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn legacy_web_dist_layout_remains_supported() {
        // Given(前提条件): JS_ROOT 只有旧布局 web/dist
        // When(触发动作): validate_root 校验根目录并定位前端成品目录
        // Then(预期结果): 校验通过，前端成品目录仍解析为 web/dist（向后兼容）
        let root = fixture_root();
        assert_eq!(web_dist_dir(&root), root.join("web/dist"));
        assert!(validate_root(&root).is_ok());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn dist_web_layout_wins_when_both_exist() {
        // Given(前提条件): JS_ROOT 同时存在 dist/web 与旧布局 web/dist
        // When(触发动作): 定位前端成品目录
        // Then(预期结果): 优先使用新布局 dist/web
        let root = fixture_root_dist_web();
        std::fs::create_dir_all(root.join("web/dist/plugins")).unwrap();
        std::fs::write(root.join("web/dist/index.html"), "<html>legacy</html>").unwrap();
        std::fs::write(
            root.join("web/dist/plugins/manifest.json"),
            r#"{"rev":"legacy","entries":[]}"#,
        )
        .unwrap();
        assert_eq!(web_dist_dir(&root), root.join("dist/web"));
        std::fs::remove_dir_all(root).unwrap();
    }
}
