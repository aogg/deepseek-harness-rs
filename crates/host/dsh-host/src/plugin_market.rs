//! Plugin market backend aligned with the official plugin market (format 1
//! indexes, Discover listing/search, README detail and exact install targets).
//!
//! Configured index sources live in `<profile>/plugin-market.json` as
//! `{"indexes": ["https://…/index.json", "git+https://…?path=index.json&ref=main"]}`.
//! HTTP(S) indexes are fetched directly; `git+https` / `git+ssh` indexes are
//! shallow-cloned into `<profile>/.plugin-market` and the referenced JSON file
//! is read from the repository. Responses are validated against market index
//! format 1 and cached for ten minutes.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::body::{Body, to_bytes};
use dsh_host_webserver::{RouteDisposer, WebRoute, WebRouteKind, WebServer};
use http::{Method, Response, StatusCode, header};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

const CACHE_TTL: Duration = Duration::from_secs(600);
const MAX_INDEX_BYTES: usize = 32 * 1024 * 1024;
const MAX_DETAIL_BYTES: usize = 1024 * 1024;
const CONFIG_FILE: &str = "plugin-market.json";

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent("dsh-plugin-market/1")
        .build()
        .map_err(|error| format!("无法创建网络客户端：{error}"))
}

/// Validate and normalize one configured index URL (official `normalizeIndexUrl`).
pub fn normalize_index_url(text: &str) -> Result<String, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("索引地址不能为空".into());
    }
    if text.len() > 2048 || text.chars().any(|ch| ch.is_control() || ch.is_whitespace()) {
        return Err("索引地址无效".into());
    }
    let Some(rest) = text.strip_prefix("git+") else {
        let (scheme, remainder) = text
            .split_once("://")
            .ok_or_else(|| format!("索引地址必须是绝对 URL 或 git+https 地址：{text}"))?;
        if scheme != "https" && scheme != "http" {
            return Err(format!("索引地址仅支持 http 或 https：{text}"));
        }
        if remainder.is_empty() || text.contains('#') || remainder.contains('@') {
            return Err(format!("索引地址不能包含凭据或片段：{text}"));
        }
        return Ok(text.to_string());
    };
    let (scheme, remainder) = rest
        .split_once("://")
        .ok_or_else(|| "Git 索引地址必须使用 git+https:// 或 git+ssh://".to_string())?;
    if scheme != "https" && scheme != "ssh" {
        return Err("Git 索引地址必须使用 git+https:// 或 git+ssh://".into());
    }
    if remainder.is_empty() || text.contains('#') {
        return Err("Git 索引地址无效".into());
    }
    let (repository, query) = match rest.split_once('?') {
        Some((repository, query)) => (repository, Some(query)),
        None => (rest, None),
    };
    let mut path = "index.json".to_string();
    let mut path_given = false;
    let mut reference: Option<String> = None;
    if let Some(query) = query {
        for pair in query.split('&') {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            match key {
                "path" if !value.is_empty() && !path_given => {
                    if value.starts_with('/')
                        || value.split('/').any(|part| matches!(part, "" | "." | ".."))
                    {
                        return Err("索引文件路径必须是仓库内的相对路径".into());
                    }
                    path = value.to_string();
                    path_given = true;
                }
                "ref" if reference.is_none() && !value.is_empty() => {
                    reference = Some(value.to_string());
                }
                _ => return Err("Git 索引地址只接受一个 path 和一个 ref 参数".into()),
            }
        }
    }
    let mut options = Vec::new();
    if path != "index.json" {
        options.push(format!("path={path}"));
    }
    if let Some(reference) = reference {
        options.push(format!("ref={reference}"));
    }
    if options.is_empty() {
        Ok(format!("git+{repository}"))
    } else {
        Ok(format!("git+{repository}?{}", options.join("&")))
    }
}

fn split_git_source(url: &str) -> Result<(String, String, Option<String>), String> {
    let rest = url
        .strip_prefix("git+")
        .ok_or_else(|| "不是 Git 索引地址".to_string())?;
    let (repository, query) = match rest.split_once('?') {
        Some((repository, query)) => (repository, Some(query)),
        None => (rest, None),
    };
    let mut path = "index.json".to_string();
    let mut reference = None;
    if let Some(query) = query {
        for pair in query.split('&') {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            match key {
                "path" if !value.is_empty() => path = value.to_string(),
                "ref" if !value.is_empty() => reference = Some(value.to_string()),
                _ => {}
            }
        }
    }
    Ok((repository.to_string(), path, reference))
}

fn cache_root(profile_dir: &Path) -> PathBuf {
    profile_dir.join(".plugin-market")
}

fn cache_key(url: &str) -> String {
    format!("{:x}", Sha256::digest(url.as_bytes()))
}

fn read_cached_index(profile_dir: &Path, url: &str) -> Option<Value> {
    let path = cache_root(profile_dir)
        .join("indexes")
        .join(format!("{}.json", cache_key(url)));
    let raw = std::fs::read(&path).ok()?;
    let cached: Value = serde_json::from_slice(&raw).ok()?;
    let fetched = cached.get("fetchedAt").and_then(Value::as_u64)?;
    if now_ms().saturating_sub(fetched) > CACHE_TTL.as_millis() as u64 {
        return None;
    }
    cached.get("index").cloned()
}

fn write_cached_index(profile_dir: &Path, url: &str, index: &Value) {
    let dir = cache_root(profile_dir).join("indexes");
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join(format!("{}.json", cache_key(url)));
    let payload = json!({"fetchedAt": now_ms(), "index": index});
    let _ = std::fs::write(path, payload.to_string());
}

fn localized_text(value: &Value, path: &str) -> Result<Value, String> {
    if let Some(text) = value.as_str() {
        if text.trim().is_empty() {
            return Err(format!("{path} 不能为空"));
        }
        return Ok(Value::String(text.to_string()));
    }
    let object = value
        .as_object()
        .ok_or_else(|| format!("{path} 必须是字符串或语言映射"))?;
    let mut result = Map::new();
    for (language, member) in object {
        let valid_language = language.split('-').all(|part| {
            !part.is_empty()
                && part.len() <= 8
                && part
                    .chars()
                    .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit())
        }) && language
            .split('-')
            .next()
            .is_some_and(|first| (2..=8).contains(&first.len()));
        if !valid_language {
            return Err(format!("{path}.{language} 不是合法的语言标识"));
        }
        let text = member
            .as_str()
            .filter(|text| !text.trim().is_empty())
            .ok_or_else(|| format!("{path}.{language} 必须是非空字符串"))?;
        result.insert(language.clone(), Value::String(text.to_string()));
    }
    if !result.contains_key("en") {
        return Err(format!("{path} 必须包含 en"));
    }
    Ok(Value::Object(result))
}

fn display_text(value: &Value) -> String {
    if let Some(text) = value.as_str() {
        return text.to_string();
    }
    if let Some(object) = value.as_object() {
        for key in ["zh-CN", "zh", "en"] {
            if let Some(text) = object.get(key).and_then(Value::as_str) {
                return text.to_string();
            }
        }
        if let Some((_, text)) = object.iter().next() {
            if let Some(text) = text.as_str() {
                return text.to_string();
            }
        }
    }
    String::new()
}

fn valid_package_name(name: &str) -> bool {
    if name.is_empty() || name.len() > 214 {
        return false;
    }
    let valid = |part: &str| {
        !part.is_empty()
            && !part.starts_with('.')
            && !part.starts_with('_')
            && part.bytes().all(|byte| {
                byte.is_ascii_lowercase()
                    || byte.is_ascii_digit()
                    || matches!(byte, b'.' | b'_' | b'~' | b'-')
            })
    };
    match name.split_once('/') {
        Some((scope, plain)) => scope.starts_with('@') && valid(&scope[1..]) && valid(plain),
        None => valid(name),
    }
}

fn valid_http_url(text: &str) -> bool {
    (text.starts_with("https://") || text.starts_with("http://"))
        && !text.contains(' ')
        && !text.chars().any(char::is_control)
        && !text.contains('@')
        && !text.contains('#')
}

fn local_version() -> String {
    std::env::var("DSH_RUNTIME_VERSION")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string())
}

fn parse_version(text: &str) -> Option<(u64, u64, u64)> {
    let core = text.trim().trim_start_matches(['v', 'V']);
    let core = core.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().unwrap_or("0").parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    Some((major, minor, patch))
}

/// Approximate npm semver range check (exact release version, ignoring
/// prerelease tags), covering `^`, `~`, comparators and `||` alternatives.
pub fn range_matches(range: &str, version: &str) -> bool {
    let Some(current) = parse_version(version) else {
        return false;
    };
    let range = range.trim();
    if range.is_empty() || range == "*" || range == "latest" {
        return true;
    }
    range.split("||").any(|alternative| {
        alternative.split_whitespace().all(|clause| {
            let (operator, target) = if let Some(rest) = clause.strip_prefix(">=") {
                (">=", rest)
            } else if let Some(rest) = clause.strip_prefix("<=") {
                ("<=", rest)
            } else if let Some(rest) = clause.strip_prefix('>') {
                (">", rest)
            } else if let Some(rest) = clause.strip_prefix('<') {
                ("<", rest)
            } else if let Some(rest) = clause.strip_prefix('^') {
                ("^", rest)
            } else if let Some(rest) = clause.strip_prefix('~') {
                ("~", rest)
            } else if let Some(rest) = clause.strip_prefix('=') {
                ("=", rest)
            } else {
                ("=", clause)
            };
            let Some(target) = parse_version(target) else {
                return false;
            };
            match operator {
                ">=" => current >= target,
                "<=" => current <= target,
                ">" => current > target,
                "<" => current < target,
                "=" => current == target,
                "^" => {
                    let upper = if target.0 > 0 {
                        (target.0 + 1, 0, 0)
                    } else if target.1 > 0 {
                        (0, target.1 + 1, 0)
                    } else {
                        (0, 0, target.2 + 1)
                    };
                    current >= target && current < upper
                }
                "~" => {
                    let upper = (target.0, target.1 + 1, 0);
                    current >= target && current < upper
                }
                _ => false,
            }
        })
    })
}

/// Validate one format-1 market index and normalize versions to descending
/// SemVer precedence. Unknown members are dropped.
pub fn validate_market_index(value: &Value, index_url: &str) -> Result<Value, String> {
    let object = value
        .as_object()
        .ok_or_else(|| "$ 必须是对象".to_string())?;
    if object.get("format").and_then(Value::as_u64) != Some(1) {
        return Err("$.format 必须为 1".into());
    }
    let title = localized_text(
        object.get("title").ok_or_else(|| "$.title 缺失".to_string())?,
        "$.title",
    )?;
    let description = match object.get("description") {
        Some(value) if !value.is_null() => Some(localized_text(value, "$.description")?),
        _ => None,
    };
    let empty = Map::new();
    let metadata = object.get("metadata").and_then(Value::as_object).unwrap_or(&empty);
    let declared = |group: &str| -> Map<String, Value> {
        metadata
            .get(group)
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default()
    };
    let categories = declared("categories");
    let labels = declared("labels");
    let sort_keys = declared("sortKeys");
    let plugins_value = object
        .get("plugins")
        .and_then(Value::as_array)
        .ok_or_else(|| "$.plugins 必须是数组".to_string())?;
    let mut plugins = Vec::new();
    let mut names = std::collections::HashSet::new();
    for (position, entry) in plugins_value.iter().enumerate() {
        let path = format!("$.plugins[{position}]");
        let entry = entry
            .as_object()
            .ok_or_else(|| format!("{path} 必须是对象"))?;
        let name = entry
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{path}.name 缺失"))?;
        if !valid_package_name(name) {
            return Err(format!("{path}.name 不是合法的 npm 包名"));
        }
        if !names.insert(name.to_string()) {
            return Err(format!("{path}.name 重复：{name}"));
        }
        let mut plugin = Map::new();
        plugin.insert("name".into(), json!(name));
        for field in ["title", "description"] {
            if let Some(value) = entry.get(field).filter(|value| !value.is_null()) {
                plugin.insert(field.into(), localized_text(value, &format!("{path}.{field}"))?);
            }
        }
        if let Some(icon) = entry.get("icon").and_then(Value::as_str) {
            let base64 = icon.starts_with("data:image/");
            let remote = valid_http_url(icon);
            if base64 || remote {
                plugin.insert("icon".into(), json!(icon));
            }
        }
        for field in ["author"] {
            if let Some(value) = entry.get(field).and_then(Value::as_str) {
                plugin.insert(field.into(), json!(value));
            }
        }
        for field in ["homepage"] {
            if let Some(value) = entry.get(field).and_then(Value::as_str) {
                if !valid_http_url(value) {
                    return Err(format!("{path}.{field} 必须是绝对 http(s) URL"));
                }
                plugin.insert(field.into(), json!(value));
            }
        }
        if let Some(repository) = entry.get("repository").filter(|value| !value.is_null()) {
            let repo = repository
                .as_object()
                .ok_or_else(|| format!("{path}.repository 必须是对象"))?;
            let url = repo
                .get("url")
                .and_then(Value::as_str)
                .filter(|url| valid_http_url(url))
                .ok_or_else(|| format!("{path}.repository.url 必须是绝对 http(s) URL"))?;
            let mut normalized = Map::new();
            normalized.insert("url".into(), json!(url));
            if let Some(directory) = repo.get("directory").and_then(Value::as_str) {
                if !directory.is_empty()
                    && !directory.starts_with('/')
                    && !directory.split('/').any(|part| matches!(part, "." | ".."))
                {
                    normalized.insert("directory".into(), json!(directory));
                }
            }
            plugin.insert("repository".into(), Value::Object(normalized));
        }
        // metadata
        let raw_metadata = entry.get("metadata").and_then(Value::as_object);
        let mut meta = Map::new();
        if let Some(category) = raw_metadata
            .and_then(|meta| meta.get("category"))
            .and_then(Value::as_str)
        {
            if !categories.contains_key(category) {
                return Err(format!("{path}.metadata.category 引用了未声明的分类 {category:?}"));
            }
            meta.insert("category".into(), json!(category));
        }
        let keywords: Vec<Value> = raw_metadata
            .and_then(|meta| meta.get("keywords"))
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|keyword| json!(keyword))
                    .collect()
            })
            .unwrap_or_default();
        meta.insert("keywords".into(), Value::Array(keywords));
        let mut plugin_labels = Vec::new();
        if let Some(items) = raw_metadata
            .and_then(|meta| meta.get("labels"))
            .and_then(Value::as_array)
        {
            for item in items {
                if let Some(label) = item.as_str() {
                    if !labels.contains_key(label) {
                        return Err(format!("{path}.metadata.labels 引用了未声明的标签 {label:?}"));
                    }
                    if !plugin_labels.iter().any(|existing| existing == label) {
                        plugin_labels.push(label.to_string());
                    }
                }
            }
        }
        meta.insert(
            "labels".into(),
            Value::Array(plugin_labels.iter().cloned().map(Value::String).collect()),
        );
        let mut sort_values = Map::new();
        if let Some(map) = raw_metadata
            .and_then(|meta| meta.get("sortKeys"))
            .and_then(Value::as_object)
        {
            for (key, value) in map {
                if !sort_keys.contains_key(key) {
                    return Err(format!("{path}.metadata.sortKeys 引用了未声明的排序键 {key:?}"));
                }
                if value.is_null() {
                    continue;
                }
                if let Some(number) = value.as_f64() {
                    if number.is_finite() {
                        sort_values.insert(key.clone(), json!(number));
                    }
                }
            }
        }
        meta.insert("sortKeys".into(), Value::Object(sort_values));
        plugin.insert("metadata".into(), Value::Object(meta));
        // versions
        let versions = entry
            .get("versions")
            .and_then(Value::as_array)
            .filter(|versions| !versions.is_empty())
            .ok_or_else(|| format!("{path}.versions 必须是非空数组"))?;
        let mut normalized_versions = Vec::new();
        let mut parsed_versions = Vec::new();
        let mut seen_versions = std::collections::HashSet::new();
        for (version_index, version) in versions.iter().enumerate() {
            let version_path = format!("{path}.versions[{version_index}]");
            let version = version
                .as_object()
                .ok_or_else(|| format!("{version_path} 必须是对象"))?;
            let version_text = version
                .get("version")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("{version_path}.version 缺失"))?;
            let parsed = semver::Version::parse(version_text)
                .map_err(|_| format!("{version_path}.version 不是精确 SemVer 版本"))?;
            if !seen_versions.insert(version_text.to_string()) {
                return Err(format!("{version_path}.version 重复"));
            }
            let publish_timestamp = version
                .get("publishTimestamp")
                .and_then(Value::as_f64)
                .filter(|value| value.is_finite())
                .ok_or_else(|| format!("{version_path}.publishTimestamp 必须是数字"))?;
            let source = version
                .get("source")
                .and_then(Value::as_object)
                .ok_or_else(|| format!("{version_path}.source 必须是对象"))?;
            let source_type = source
                .get("type")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("{version_path}.source.type 缺失"))?;
            let mut normalized_source = Map::new();
            match source_type {
                "npm" => {
                    normalized_source.insert("type".into(), json!("npm"));
                    if let Some(registry) = source.get("registry").and_then(Value::as_str) {
                        if !valid_http_url(registry) {
                            return Err(format!("{version_path}.source.registry 无效"));
                        }
                        normalized_source.insert("registry".into(), json!(registry));
                    }
                }
                "git" => {
                    let url = source
                        .get("url")
                        .and_then(Value::as_str)
                        .filter(|url| valid_http_url(url))
                        .ok_or_else(|| format!("{version_path}.source.url 无效"))?;
                    let commit = source
                        .get("commit")
                        .and_then(Value::as_str)
                        .filter(|commit| {
                            commit.len() == 40
                                && commit.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
                        })
                        .ok_or_else(|| format!("{version_path}.source.commit 必须是 40 位小写 SHA"))?;
                    normalized_source.insert("type".into(), json!("git"));
                    normalized_source.insert("url".into(), json!(url));
                    normalized_source.insert("commit".into(), json!(commit));
                    if let Some(package_path) = source.get("path").and_then(Value::as_str) {
                        if package_path.is_empty()
                            || package_path.starts_with('/')
                            || package_path.split('/').any(|part| matches!(part, "." | ".."))
                        {
                            return Err(format!("{version_path}.source.path 必须是相对路径"));
                        }
                        normalized_source.insert("path".into(), json!(package_path));
                    }
                }
                _ => return Err(format!("{version_path}.source.type 必须是 npm 或 git")),
            }
            let dsh = version
                .get("engines")
                .and_then(Value::as_object)
                .and_then(|engines| engines.get("dsh"))
                .and_then(Value::as_str)
                .map(str::to_string);
            let mut normalized = Map::new();
            normalized.insert("version".into(), json!(version_text));
            normalized.insert("publishTimestamp".into(), json!(publish_timestamp));
            normalized.insert("source".into(), Value::Object(normalized_source));
            normalized.insert(
                "engines".into(),
                if let Some(dsh) = &dsh {
                    json!({"dsh": dsh})
                } else {
                    json!({})
                },
            );
            normalized_versions.push(Value::Object(normalized));
            parsed_versions.push((parsed, normalized_versions.len() - 1));
        }
        parsed_versions.sort_by(|left, right| right.0.cmp(&left.0));
        let sorted_versions: Vec<Value> = parsed_versions
            .into_iter()
            .map(|(_, index)| normalized_versions[index].clone())
            .collect();
        plugin.insert("versions".into(), Value::Array(sorted_versions));
        plugins.push(Value::Object(plugin));
    }
    let mut index = Map::new();
    index.insert("format".into(), json!(1));
    index.insert("title".into(), title);
    if let Some(description) = description {
        index.insert("description".into(), description);
    }
    let mut normalized_metadata = Map::new();
    for (group, map) in [
        ("categories", categories),
        ("labels", labels),
        ("sortKeys", sort_keys),
    ] {
        let mut output = Map::new();
        for (id, declaration) in map {
            if let Some(declaration) = declaration.as_object() {
                if let Some(title) = declaration.get("title") {
                    if let Ok(title) = localized_text(title, &format!("metadata.{group}.{id}.title")) {
                        let mut item = Map::new();
                        item.insert("title".into(), title);
                        if group == "sortKeys" {
                            let order = declaration
                                .get("order")
                                .and_then(Value::as_str)
                                .filter(|order| *order == "asc" || *order == "desc")
                                .unwrap_or("desc");
                            item.insert("order".into(), json!(order));
                        }
                        output.insert(id.clone(), Value::Object(item));
                    }
                }
            }
        }
        normalized_metadata.insert(group.into(), Value::Object(output));
    }
    index.insert("metadata".into(), Value::Object(normalized_metadata));
    index.insert("plugins".into(), Value::Array(plugins));
    let _ = index_url;
    Ok(Value::Object(index))
}

/// Exact pnpm install target for one market version (official `marketInstallTarget`).
pub fn install_target(name: &str, version: &Value) -> Value {
    let version_text = version
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let source = version.get("source").cloned().unwrap_or(Value::Null);
    if source.get("type").and_then(Value::as_str) == Some("git") {
        let url = source
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let repository = if url.ends_with(".git") {
            url.to_string()
        } else {
            format!("{url}.git")
        };
        let commit = source
            .get("commit")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let path = source
            .get("path")
            .and_then(Value::as_str)
            .map(|path| format!("&path:/{path}"))
            .unwrap_or_default();
        json!({"spec": format!("git+{repository}#{commit}{path}")})
    } else {
        let mut target = Map::new();
        target.insert("spec".into(), json!(format!("{name}@{version_text}")));
        if let Some(registry) = source.get("registry").and_then(Value::as_str) {
            target.insert("registry".into(), json!(registry));
        }
        Value::Object(target)
    }
}

async fn fetch_bytes(url: &str, limit: usize) -> Result<Vec<u8>, String> {
    let response = client()?
        .get(url)
        .send()
        .await
        .map_err(|error| format!("请求失败：{error}"))?;
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status().as_u16()));
    }
    if let Some(length) = response.content_length() {
        if length as usize > limit {
            return Err("响应体过大".into());
        }
    }
    let mut bytes = Vec::new();
    let mut stream = response.bytes_stream();
    use futures::StreamExt;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| error.to_string())?;
        if bytes.len() + chunk.len() > limit {
            return Err("响应体过大".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn git_shallow_index(profile_dir: &Path, url: &str) -> Result<Value, String> {
    let (repository, path, reference) = split_git_source(url)?;
    let key = cache_key(url);
    let marker = cache_root(profile_dir).join("indexes").join(format!("{key}.fetched"));
    let repo_dir = cache_root(profile_dir).join("repositories").join(format!("index-{key}"));
    let marker_fresh = marker
        .exists()
        .then(|| {
            std::fs::read_to_string(&marker)
                .ok()
                .and_then(|value| value.trim().parse::<u64>().ok())
                .map(|fetched| now_ms().saturating_sub(fetched) <= CACHE_TTL.as_millis() as u64)
        })
        .flatten()
        .unwrap_or(false);
    if marker_fresh && repo_dir.is_dir() {
        let content = std::fs::read(repo_dir.join(&path))
            .map_err(|error| format!("读取 Git 索引文件失败：{error}"))?;
        return serde_json::from_slice::<Value>(&content)
            .map_err(|error| format!("Git 索引不是有效 JSON：{error}"));
    }
    let _ = std::fs::remove_dir_all(&repo_dir);
    if let Some(parent) = repo_dir.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let mut command = std::process::Command::new("git");
    command
        .arg("clone")
        .arg("--depth")
        .arg("1")
        .arg("--filter=blob:none")
        .arg("--no-tags");
    if let Some(reference) = &reference {
        command.arg("--branch").arg(reference);
    }
    command
        .arg(&repository)
        .arg(&repo_dir)
        .env("GIT_TERMINAL_PROMPT", "0");
    let output = command.output().map_err(|error| format!("无法运行 git：{error}"))?;
    if !output.status.success() {
        return Err(format!(
            "Git 索引克隆失败：{}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let content = std::fs::read(repo_dir.join(&path))
        .map_err(|error| format!("读取 Git 索引文件失败：{error}"))?;
    let value: Value = serde_json::from_slice(&content)
        .map_err(|error| format!("Git 索引不是有效 JSON：{error}"))?;
    if let Some(parent) = marker.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(marker, now_ms().to_string());
    Ok(value)
}

async fn load_index(profile_dir: &Path, url: &str) -> Result<Value, String> {
    if let Some(cached) = read_cached_index(profile_dir, url) {
        return Ok(cached);
    }
    let raw = if url.starts_with("git+") {
        let profile = profile_dir.to_path_buf();
        let url = url.to_string();
        tokio::task::spawn_blocking(move || git_shallow_index(&profile, &url))
            .await
            .map_err(|error| format!("Git 索引读取失败：{error}"))??
    } else {
        let bytes = fetch_bytes(url, MAX_INDEX_BYTES).await?;
        serde_json::from_slice::<Value>(&bytes)
            .map_err(|error| format!("索引不是有效 JSON：{error}"))?
    };
    let index = validate_market_index(&raw, url)?;
    write_cached_index(profile_dir, url, &index);
    Ok(index)
}

fn read_indexes(profile_dir: &Path) -> Vec<String> {
    let raw = std::fs::read_to_string(profile_dir.join(CONFIG_FILE)).unwrap_or_default();
    let value: Value = serde_json::from_str(&raw).unwrap_or_else(|_| json!({}));
    value
        .get("indexes")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn write_indexes(profile_dir: &Path, indexes: &[String]) -> Result<(), String> {
    std::fs::create_dir_all(profile_dir).map_err(|error| error.to_string())?;
    std::fs::write(
        profile_dir.join(CONFIG_FILE),
        json!({"indexes": indexes}).to_string(),
    )
    .map_err(|error| format!("写入插件市场配置失败：{error}"))
}

fn installed_version(profile_dir: &Path, name: &str) -> Option<String> {
    let manifest: Value = serde_json::from_slice(
        &std::fs::read(profile_dir.join("node_modules").join(name).join("package.json")).ok()?,
    )
    .ok()?;
    manifest.get("version").and_then(Value::as_str).map(str::to_string)
}

fn entry_view(profile_dir: &Path, index_url: &str, index_title: &str, plugin: &Value) -> Value {
    let name = plugin.get("name").and_then(Value::as_str).unwrap_or_default();
    let versions = plugin
        .get("versions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let latest = versions.first().cloned().unwrap_or(Value::Null);
    let runtime = local_version();
    let engine = latest.pointer("/engines/dsh").and_then(Value::as_str);
    let compatible = engine.map(|range| range_matches(range, &runtime)).unwrap_or(true);
    let install = install_target(name, &latest);
    let summary_versions: Vec<Value> = versions
        .iter()
        .map(|version| {
            let version_text = version.get("version").and_then(Value::as_str).unwrap_or_default();
            let target = install_target(name, version);
            json!({
                "version": version_text,
                "publishTimestamp": version.get("publishTimestamp").cloned().unwrap_or(json!(0)),
                "engines": version.get("engines").cloned().unwrap_or(json!({})),
                "sourceType": version.pointer("/source/type").cloned().unwrap_or(json!("npm")),
                "install": target,
            })
        })
        .collect();
    let installed = installed_version(profile_dir, name);
    json!({
        "name": name,
        "title": plugin.get("title").map(display_text).unwrap_or_default(),
        "description": plugin.get("description").map(display_text).unwrap_or_default(),
        "icon": plugin.get("icon").cloned().unwrap_or(Value::Null),
        "author": plugin.get("author").cloned().unwrap_or(Value::Null),
        "homepage": plugin.get("homepage").cloned().unwrap_or(Value::Null),
        "repository": plugin.get("repository").cloned().unwrap_or(Value::Null),
        "metadata": plugin.get("metadata").cloned().unwrap_or(json!({"keywords":[],"labels":[]})),
        "latestVersion": latest.get("version").cloned().unwrap_or(Value::Null),
        "publishTimestamp": latest.get("publishTimestamp").cloned().unwrap_or(json!(0)),
        "installed": installed.is_some(),
        "installedVersion": installed,
        "compatible": compatible,
        "indexUrl": index_url,
        "indexTitle": index_title,
        "install": install,
        "versions": summary_versions,
    })
}

struct LoadedSource {
    url: String,
    index: Option<Value>,
    error: Option<String>,
}
async fn load_sources(profile_dir: &Path, indexes: &[String]) -> Vec<LoadedSource> {
    let mut sources = Vec::new();
    for url in indexes {
        match load_index(profile_dir, url).await {
            Ok(index) => sources.push(LoadedSource {
                url: url.clone(),
                index: Some(index),
                error: None,
            }),
            Err(error) => sources.push(LoadedSource {
                url: url.clone(),
                index: None,
                error: Some(error),
            }),
        }
    }
    sources
}

async fn state(profile_dir: &Path) -> Value {
    let indexes = read_indexes(profile_dir);
    let sources = load_sources(profile_dir, &indexes).await;
    let mut views = Vec::new();
    for source in sources {
        match source.index {
            Some(index) => {
                let title_value = index.get("title").cloned().unwrap_or(json!(""));
                let title = display_text(&title_value);
                let plugins: Vec<Value> = index
                    .get("plugins")
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .map(|plugin| entry_view(profile_dir, &source.url, &title, plugin))
                            .collect()
                    })
                    .unwrap_or_default();
                views.push(json!({
                    "url": source.url,
                    "ok": true,
                    "title": title,
                    "description": index.get("description").map(display_text).unwrap_or_default(),
                    "metadata": index.get("metadata").cloned().unwrap_or(json!({})),
                    "plugins": plugins,
                }));
            }
            None => views.push(json!({
                "url": source.url,
                "ok": false,
                "error": source.error.unwrap_or_else(|| "索引读取失败".into()),
                "plugins": [],
            })),
        }
    }
    json!({"indexes": indexes, "sources": views, "revision": crate::plugin_hmr::revision()})
}

async fn search(profile_dir: &Path, input: &Value) -> Result<Value, String> {
    let indexes = read_indexes(profile_dir);
    let sources = load_sources(profile_dir, &indexes).await;
    let query = input
        .get("query")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    let category = input.get("category").and_then(Value::as_str);
    let label = input.get("label").and_then(Value::as_str);
    let index_filter = input.get("indexUrl").and_then(Value::as_str);
    let sort = input.get("sort").and_then(Value::as_str).unwrap_or("default");
    let order = input.get("order").and_then(Value::as_str).unwrap_or("");
    let limit = input
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(50)
        .clamp(1, 100) as usize;
    let mut entries = Vec::new();
    let mut categories = Map::new();
    let mut labels = Map::new();
    let mut sources_view = Vec::new();
    for source in sources {
        match source.index {
            None => sources_view.push(json!({"url": source.url, "ok": false, "error": source.error})),
            Some(index) => {
                sources_view.push(json!({"url": source.url, "ok": true, "title": index.get("title").map(display_text).unwrap_or_default()}));
                if let Some(map) = index.pointer("/metadata/categories").and_then(Value::as_object) {
                    for (key, value) in map {
                        categories.entry(key.clone()).or_insert(value.clone());
                    }
                }
                if let Some(map) = index.pointer("/metadata/labels").and_then(Value::as_object) {
                    for (key, value) in map {
                        labels.entry(key.clone()).or_insert(value.clone());
                    }
                }
                let title = index.get("title").map(display_text).unwrap_or_default();
                for plugin in index.get("plugins").and_then(Value::as_array).into_iter().flatten() {
                    let entry = entry_view(profile_dir, &source.url, &title, plugin);
                    if let Some(filter) = index_filter {
                        if source.url != filter {
                            continue;
                        }
                    }
                    if let Some(category) = category {
                        if entry.pointer("/metadata/category").and_then(Value::as_str) != Some(category) {
                            continue;
                        }
                    }
                    if let Some(label) = label {
                        let has = entry
                            .pointer("/metadata/labels")
                            .and_then(Value::as_array)
                            .is_some_and(|labels| labels.iter().any(|item| item.as_str() == Some(label)));
                        if !has {
                            continue;
                        }
                    }
                    if !query.is_empty() {
                        let haystack = format!(
                            "{} {} {} {} {}",
                            entry.get("name").and_then(Value::as_str).unwrap_or_default(),
                            entry.get("title").and_then(Value::as_str).unwrap_or_default(),
                            entry.get("description").and_then(Value::as_str).unwrap_or_default(),
                            entry.get("author").and_then(Value::as_str).unwrap_or_default(),
                            entry
                                .pointer("/metadata/keywords")
                                .and_then(Value::as_array)
                                .map(|items| items.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "))
                                .unwrap_or_default()
                        )
                        .to_lowercase();
                        if !query.split_whitespace().all(|term| haystack.contains(term)) {
                            continue;
                        }
                    }
                    entries.push(entry);
                }
            }
        }
    }
    let total = entries.len();
    match sort {
        "name" => entries.sort_by(|left, right| {
            let a = left.get("name").and_then(Value::as_str).unwrap_or_default().to_lowercase();
            let b = right.get("name").and_then(Value::as_str).unwrap_or_default().to_lowercase();
            if order == "desc" { b.cmp(&a) } else { a.cmp(&b) }
        }),
        "updated" | "published" => entries.sort_by(|left, right| {
            let a = left.get("publishTimestamp").and_then(Value::as_f64).unwrap_or(0.0);
            let b = right.get("publishTimestamp").and_then(Value::as_f64).unwrap_or(0.0);
            if order == "asc" { a.partial_cmp(&b).unwrap_or(std::cmp::Ordering::Equal) } else { b.partial_cmp(&a).unwrap_or(std::cmp::Ordering::Equal) }
        }),
        _ => {}
    }
    entries.truncate(limit);
    Ok(json!({
        "entries": entries,
        "total": total,
        "categories": categories,
        "labels": labels,
        "sources": sources_view,
    }))
}

async fn fetch_readme(profile_dir: &Path, name: &str, version: &Value, plugin: &Value) -> Result<(String, String), String> {
    let version_text = version.get("version").and_then(Value::as_str).unwrap_or_default();
    let source = version.get("source").cloned().unwrap_or(Value::Null);
    if source.get("type").and_then(Value::as_str) == Some("git") {
        let url = source.get("url").and_then(Value::as_str).unwrap_or_default();
        let commit = source.get("commit").and_then(Value::as_str).unwrap_or_default();
        let package_path = source.get("path").and_then(Value::as_str).unwrap_or_default();
        let Some(rest) = url.split_once("github.com/").map(|(_, rest)| rest) else {
            return Err("暂不支持读取该 Git 仓库的 README".into());
        };
        let rest = rest.trim_end_matches(".git").trim_end_matches('/');
        let mut parts = rest.split('/');
        let owner = parts.next().unwrap_or_default();
        let repo = parts.next().unwrap_or_default();
        if owner.is_empty() || repo.is_empty() {
            return Err("Git 仓库地址无法解析 README 位置".into());
        }
        let mut errors = Vec::new();
        for file in ["README.md", "README.zh-CN.md", "readme.md"] {
            let location = if package_path.is_empty() {
                format!("{owner}/{repo}/{commit}/{file}")
            } else {
                format!("{owner}/{repo}/{commit}/{package_path}/{file}")
            };
            let raw_url = format!("https://raw.githubusercontent.com/{location}");
            match fetch_bytes(&raw_url, MAX_DETAIL_BYTES).await {
                Ok(bytes) => {
                    return Ok((String::from_utf8_lossy(&bytes).to_string(), raw_url));
                }
                Err(error) => errors.push(format!("{raw_url}: {error}")),
            }
        }
        return Err(format!("未找到 README（{}）", errors.join("; ")));
    }
    let _ = (plugin, profile_dir);
    let mut errors = Vec::new();
    for base in [
        "https://cdn.jsdelivr.net/npm",
        "https://unpkg.com",
        "https://registry.npmmirror.com",
    ] {
        let url = if base.starts_with("https://registry") {
            format!("{base}/{name}/{version_text}/files/README.md")
        } else {
            format!("{base}/{name}@{version_text}/README.md")
        };
        match fetch_bytes(&url, MAX_DETAIL_BYTES).await {
            Ok(bytes) => return Ok((String::from_utf8_lossy(&bytes).to_string(), url)),
            Err(error) => errors.push(format!("{url}: {error}")),
        }
    }
    Err(format!("未找到 README（{}）", errors.join("; ")))
}

async fn detail(profile_dir: &Path, input: &Value) -> Result<Value, String> {
    let name = input
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .ok_or_else(|| "缺少插件名称".to_string())?;
    let wanted_version = input.get("version").and_then(Value::as_str);
    let indexes = read_indexes(profile_dir);
    let sources = load_sources(profile_dir, &indexes).await;
    for source in &sources {
        let Some(index) = source.index.as_ref() else {
            continue;
        };
        let Some(plugin) = index
            .get("plugins")
            .and_then(Value::as_array)
            .and_then(|items| items.iter().find(|item| item.get("name").and_then(Value::as_str) == Some(name)))
        else {
            continue;
        };
        let title = index.get("title").map(display_text).unwrap_or_default();
        let entry = entry_view(profile_dir, &source.url, &title, plugin);
        let version = plugin
            .get("versions")
            .and_then(Value::as_array)
            .and_then(|versions| {
                versions.iter().find(|version| {
                    wanted_version.is_none()
                        || version.get("version").and_then(Value::as_str) == wanted_version
                })
            })
            .cloned()
            .ok_or_else(|| format!("未找到版本 {}", wanted_version.unwrap_or_default()))?;
        return match fetch_readme(profile_dir, name, &version, plugin).await {
            Ok((markdown, origin)) => Ok(json!({
                "entry": entry,
                "version": version,
                "detail": {"markdown": markdown, "origin": origin}
            })),
            Err(error) => Ok(json!({
                "entry": entry,
                "version": version,
                "detail": {"markdown": "", "error": error}
            })),
        };
    }
    Err(format!("未在插件市场索引中找到 {name}"))
}

async fn dispatch(profile_dir: &Path, input: Value) -> Result<Value, String> {
    let action = input
        .get("action")
        .and_then(Value::as_str)
        .ok_or_else(|| "缺少 action".to_string())?;
    match action {
        "state" => Ok(state(profile_dir).await),
        "search" => search(profile_dir, &input).await,
        "detail" => detail(profile_dir, &input).await,
        "set-indexes" => {
            let raw = input
                .get("indexes")
                .cloned()
                .unwrap_or_else(|| json!([]));
            let items = raw
                .as_array()
                .ok_or_else(|| "indexes 必须是字符串数组".to_string())?;
            if items.len() > 32 {
                return Err("最多配置 32 个插件市场索引".into());
            }
            let mut indexes = Vec::new();
            for item in items {
                let text = item
                    .as_str()
                    .ok_or_else(|| "indexes 必须是字符串数组".to_string())?;
                let normalized = normalize_index_url(text)?;
                if !indexes.contains(&normalized) {
                    indexes.push(normalized);
                }
            }
            write_indexes(profile_dir, &indexes)?;
            if input.get("refresh").and_then(Value::as_bool) == Some(true) {
                let _ = std::fs::remove_dir_all(cache_root(profile_dir).join("indexes"));
            }
            Ok(state(profile_dir).await)
        }
        "refresh" => {
            let _ = std::fs::remove_dir_all(cache_root(profile_dir).join("indexes"));
            Ok(state(profile_dir).await)
        }
        other => Err(format!("未知的插件市场操作：{other}")),
    }
}

/// Register `/__dsh-plugin-market` beside the plugin manager endpoint.
pub fn register(
    server: &Arc<WebServer>,
    home: PathBuf,
    profile: String,
    policy: crate::WebTrustPolicy,
) -> RouteDisposer {
    let profile_dir = home.join("profiles").join(profile);
    server.register(WebRoute {
        kind: WebRouteKind::Exact,
        path: "/__dsh-plugin-market".into(),
        handler: Arc::new(move |request| {
            let profile_dir = profile_dir.clone();
            let policy = policy.clone();
            Box::pin(async move {
                let trusted = request
                    .headers()
                    .get(header::HOST)
                    .and_then(|value| value.to_str().ok())
                    .is_some_and(|host| super::allowed_web_authority(host, &policy))
                    && super::trusted_web_request(&request, &policy);
                let (status, value) = if !trusted {
                    (StatusCode::FORBIDDEN, json!({"error":"请求来源不可信"}))
                } else if request.method() != Method::POST {
                    (StatusCode::METHOD_NOT_ALLOWED, json!({"error":"POST required"}))
                } else {
                    let result = async {
                        let bytes = to_bytes(Body::new(request.into_body()), 65536)
                            .await
                            .map_err(|error| error.to_string())?;
                        let input: Value =
                            serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
                        dispatch(&profile_dir, input).await
                    }
                    .await;
                    match result {
                        Ok(value) => (StatusCode::OK, value),
                        Err(error) => (StatusCode::BAD_REQUEST, json!({"error": error})),
                    }
                };
                Ok(Response::builder()
                    .status(status)
                    .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
                    .header(header::CACHE_CONTROL, "no-store")
                    .body(Body::from(value.to_string()))
                    .expect("plugin market response"))
            })
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_index() -> Value {
        json!({
            "format": 1,
            "title": {"en": "Test Market", "zh": "测试市场"},
            "description": {"en": "A test index"},
            "plugins": [{
                "name": "demo-plugin",
                "title": {"en": "Demo Plugin"},
                "description": {"en": "A demo"},
                "author": "tester",
                "versions": [{
                    "version": "1.2.3",
                    "publishTimestamp": 1700000000.0,
                    "source": {"type": "npm"}
                }]
            }]
        })
    }

    // normalize_index_url：合法 http/https 与 git 地址保留，非法 scheme、凭据、片段、路径穿越被拒绝
    #[test]
    fn normalize_index_url_accepts_http_and_rejects_unsafe_sources() {
        // Given(前提条件): 一组候选索引地址
        // When(触发动作): 逐条校验归一化
        // Then(预期结果): http/https 与 git+https/git+ssh 合法；其余 scheme、内嵌凭据、片段、路径穿越拒绝
        assert_eq!(
            normalize_index_url("https://example.com/index.json").unwrap(),
            "https://example.com/index.json"
        );
        assert_eq!(
            normalize_index_url("http://127.0.0.1:8080/index.json").unwrap(),
            "http://127.0.0.1:8080/index.json"
        );
        assert!(normalize_index_url("").is_err());
        assert!(normalize_index_url("ftp://example.com/index.json").is_err());
        assert!(normalize_index_url("https://user@example.com/index.json").is_err());
        assert!(normalize_index_url("https://example.com/a#frag").is_err());
        assert!(normalize_index_url("not-a-url").is_err());
    }

    #[test]
    fn normalize_index_url_parses_git_path_and_ref() {
        // Given(前提条件): git+https 索引带 path 与 ref 查询参数
        // When(触发动作): 归一化并解析
        // Then(预期结果): 仓库、相对路径、引用被保留；路径穿越与非法参数拒绝
        let normalized =
            normalize_index_url("git+https://example.com/repo?path=plugins/index.json&ref=main")
                .unwrap();
        assert_eq!(normalized, "git+https://example.com/repo?path=plugins/index.json&ref=main");
        assert!(normalize_index_url("git+https://example.com/repo?path=../etc").is_err());
        assert!(normalize_index_url("git+https://example.com/repo?unknown=1").is_err());
        assert!(normalize_index_url("git+ssh://git@example.com/repo").is_ok());
    }

    // range_matches：精确版本、^、~、比较符、|| 与通配符的近似 semver 判定
    #[test]
    fn range_matches_covers_caret_tilde_comparators_and_alternatives() {
        // Given(前提条件): 运行版本 1.2.3
        // When(触发动作): 逐条匹配不同范围表达式
        // Then(预期结果): 符合 npm 近似 semver 语义（忽略预发布标签）
        assert!(range_matches("^1.2.0", "1.2.3"));
        assert!(!range_matches("^1.2.0", "2.0.0"));
        assert!(range_matches("~1.2.0", "1.2.9"));
        assert!(!range_matches("~1.2.0", "1.3.0"));
        assert!(range_matches(">=1.0.0 <2.0.0", "1.2.3"));
        assert!(range_matches("*", "1.2.3"));
        assert!(range_matches("latest", "1.2.3"));
        assert!(range_matches("0.9.0 || ^1.0.0", "1.2.3"));
        assert!(!range_matches("0.9.0 || ^2.0.0", "1.2.3"));
        // 预发布标签被剥离后按核心版本比较
        assert!(range_matches("^1.2.0", "1.2.3-alpha.1"));
        // 无法解析的版本不匹配
        assert!(!range_matches("^1.0.0", "not-a-version"));
    }

    // install_target：npm 精确包@版本，git 来源固定提交
    #[test]
    fn install_target_builds_exact_npm_and_git_specs() {
        // Given(前提条件): 市场条目分别为 npm 与 git 来源版本
        // When(触发动作): 计算 pnpm 安装目标
        // Then(预期结果): npm 为 name@version（可带 registry）；git 为 git+仓库#提交
        let npm = json!({"version": "1.2.3", "source": {"type": "npm", "registry": "https://registry.example.com"}});
        let target = install_target("demo-plugin", &npm);
        assert_eq!(target["spec"], "demo-plugin@1.2.3");
        assert_eq!(target["registry"], "https://registry.example.com");

        let git = json!({
            "version": "2.0.0",
            "source": {"type": "git", "url": "https://github.com/o/r", "commit": "a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6e7f8a9b0"}
        });
        let target = install_target("demo-plugin", &git);
        assert_eq!(
            target["spec"],
            "git+https://github.com/o/r.git#a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6e7f8a9b0"
        );
    }

    // validate_market_index：合法 format-1 索引通过；格式/标题/包名/版本/来源非法均拒绝
    #[test]
    fn validate_market_index_accepts_valid_and_rejects_invalid() {
        // Given(前提条件): 合法与若干非法索引 JSON
        // When(触发动作): 校验并归一化
        // Then(预期结果): 合法索引导出插件列表；非法项给出明确错误
        let validated = validate_market_index(&valid_index(), "https://example.com/index.json").unwrap();
        let plugins = validated["plugins"].as_array().unwrap();
        assert_eq!(plugins.len(), 1);
        assert_eq!(plugins[0]["name"], "demo-plugin");
        // 版本按 SemVer 降序排列
        assert_eq!(plugins[0]["versions"][0]["version"], "1.2.3");

        let mut bad_format = valid_index();
        bad_format["format"] = json!(2);
        assert!(validate_market_index(&bad_format, "u").is_err());

        let mut missing_title = valid_index();
        missing_title.as_object_mut().unwrap().remove("title");
        assert!(validate_market_index(&missing_title, "u").is_err());

        let mut bad_name = valid_index();
        bad_name["plugins"][0]["name"] = json!("UPPER-NAME");
        assert!(validate_market_index(&bad_name, "u").is_err());

        let mut duplicate = valid_index();
        duplicate["plugins"] = json!([
            {"name":"demo-plugin","versions":[{"version":"1.0.0","publishTimestamp":1,"source":{"type":"npm"}}]},
            {"name":"demo-plugin","versions":[{"version":"1.0.1","publishTimestamp":1,"source":{"type":"npm"}}]}
        ]);
        assert!(validate_market_index(&duplicate, "u").is_err());

        let mut empty_versions = valid_index();
        empty_versions["plugins"][0]["versions"] = json!([]);
        assert!(validate_market_index(&empty_versions, "u").is_err());

        let mut bad_source = valid_index();
        bad_source["plugins"][0]["versions"][0]["source"] = json!({"type": "crate"});
        assert!(validate_market_index(&bad_source, "u").is_err());
    }

    #[test]
    fn valid_package_name_accepts_scoped_and_rejects_invalid() {
        // Given(前提条件): 候选包名字符串
        // When(触发动作): 按 npm 包名规则校验
        // Then(预期结果): 小写/数字/.-_ 与 @scope/name 合法；大写、空、路径片段拒绝
        assert!(valid_package_name("demo-plugin"));
        assert!(valid_package_name("@scope/name"));
        assert!(valid_package_name("a_b.c-1"));
        assert!(!valid_package_name(""));
        assert!(!valid_package_name("UPPER"));
        assert!(!valid_package_name("../escape"));
        assert!(!valid_package_name("@/name"));
    }
}
