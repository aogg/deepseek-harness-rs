//! 官方 dsh 0.4.0-rc.2 `settings/describe` 缺失命名空间补齐。
//!
//! 选择直接内嵌官方 `settings/describe` 导出的 schema/base 快照，再用
//! schemastery 的公开构造器还原 `Schema`，避免手写字段时和官方漂移。

use std::sync::Arc;

use dsh_schemastery::{Data, Schema};
use indexmap::IndexMap;
use serde_json::Value;

const SNAPSHOT: &str = include_str!("official_settings_namespaces.json");

fn data_from_json(value: &Value) -> Data {
    match value {
        Value::Null => Data::Null,
        Value::Bool(value) => Data::Bool(*value),
        Value::Number(value) => Data::Number(value.as_f64().unwrap_or(0.0)),
        Value::String(value) => Data::String(value.clone()),
        Value::Array(items) => Data::Array(items.iter().map(data_from_json).collect()),
        Value::Object(map) => Data::Object(
            map.iter()
                .map(|(key, value)| (key.clone(), data_from_json(value)))
                .collect(),
        ),
    }
}

fn lookup<'a>(root: &'a Value, id: &'a Value) -> Option<&'a Value> {
    if id.is_object() {
        return Some(id);
    }
    let key = if let Some(number) = id.as_u64() {
        number.to_string()
    } else {
        id.as_str()?.to_string()
    };
    root.get("refs")?.get(&key)
}

fn schema_from_node(root: &Value, id: &Value, depth: usize) -> Result<Schema, String> {
    if depth > 64 {
        return Err("official settings schema is too deep".to_string());
    }
    let node = lookup(root, id).ok_or_else(|| format!("schema ref {id} not found"))?;
    let kind = node
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| "schema node has no type".to_string())?;
    let mut schema = match kind {
        "any" => Schema::any(),
        "never" => Schema::never(),
        "const" => Schema::constant(data_from_json(
            node.get("value").unwrap_or(&Value::Null),
        )),
        "string" => Schema::string(),
        "number" => Schema::number(),
        "natural" => Schema::natural(),
        "percent" => Schema::percent(),
        "boolean" => Schema::boolean(),
        "array" => {
            let inner = node
                .get("inner")
                .or_else(|| node.get("list").and_then(|list| list.get(0)))
                .ok_or_else(|| "array schema has no inner".to_string())?;
            Schema::array(schema_from_node(root, inner, depth + 1)?)
        }
        "object" => {
            let mut dict = IndexMap::new();
            if let Some(map) = node.get("dict").and_then(Value::as_object) {
                for (key, child) in map {
                    dict.insert(key.clone(), schema_from_node(root, child, depth + 1)?);
                }
            }
            Schema::object(dict)
        }
        "dict" => {
            let inner = node
                .get("inner")
                .ok_or_else(|| "dict schema has no inner".to_string())?;
            let s_key = node
                .get("sKey")
                .map(|key| schema_from_node(root, key, depth + 1))
                .transpose()?;
            Schema::dict(schema_from_node(root, inner, depth + 1)?, s_key)
        }
        "tuple" => {
            let list = node
                .get("list")
                .and_then(Value::as_array)
                .ok_or_else(|| "tuple schema has no list".to_string())?;
            Schema::tuple(
                list.iter()
                    .map(|child| schema_from_node(root, child, depth + 1))
                    .collect::<Result<Vec<_>, _>>()?,
            )
        }
        "union" | "intersect" => {
            let list = node
                .get("list")
                .and_then(Value::as_array)
                .ok_or_else(|| format!("{kind} schema has no list"))?;
            let children = list
                .iter()
                .map(|child| schema_from_node(root, child, depth + 1))
                .collect::<Result<Vec<_>, _>>()?;
            if kind == "union" {
                Schema::union(children)
            } else {
                Schema::intersect(children)
            }
        }
        other => return Err(format!("unsupported official settings schema type {other}")),
    };
    if let Some(meta) = node.get("meta").and_then(Value::as_object) {
        if let Some(default) = meta.get("default") {
            schema = schema.default(data_from_json(default));
        }
        if let Some(required) = meta.get("required").and_then(Value::as_bool) {
            schema = schema.required(required);
        }
        if let Some(hidden) = meta.get("hidden").and_then(Value::as_bool) {
            schema = schema.hidden(hidden);
        }
        if let Some(loose) = meta.get("loose").and_then(Value::as_bool) {
            schema = schema.loose(loose);
        }
        if let Some(disabled) = meta.get("disabled").and_then(Value::as_bool) {
            schema = schema.disabled(disabled);
        }
        if let Some(collapse) = meta.get("collapse").and_then(Value::as_bool) {
            schema = schema.collapse(collapse);
        }
        if let Some(min) = meta.get("min").and_then(Value::as_f64) {
            schema = schema.min(min);
        }
        if let Some(max) = meta.get("max").and_then(Value::as_f64) {
            schema = schema.max(max);
        }
        if let Some(step) = meta.get("step").and_then(Value::as_f64) {
            schema = schema.step(step);
        }
        if let Some(description) = meta.get("description").and_then(Value::as_str) {
            schema = schema.description(description);
        }
        if let Some(role) = meta.get("role").and_then(Value::as_str) {
            schema = schema.role(role, None);
        }
    }
    Ok(schema)
}

fn schema_from_json(snapshot: &Value) -> Result<Schema, String> {
    let uid = snapshot
        .get("uid")
        .ok_or_else(|| "schema snapshot has no uid".to_string())?;
    schema_from_node(snapshot, uid, 0)
}

/// 把官方缺失的 settings namespace 注册到当前 Host（已有同名注册跳过）。
pub fn register_missing_namespaces(
    ctx: &cordis::Context,
    settings: &Arc<dsh_settings::SettingsProvider>,
) -> Result<(), String> {
    let parsed: Value = serde_json::from_str(SNAPSHOT)
        .map_err(|error| format!("official settings snapshot: {error}"))?;
    let map = parsed
        .as_object()
        .ok_or_else(|| "official settings snapshot must be an object".to_string())?;
    for (namespace, entry) in map {
        if settings.describe(dsh_settings::SettingsDescribeOptions::default())
            .iter()
            .any(|descriptor| descriptor.ns.as_str() == namespace.as_str())
        {
            continue;
        }
        let schema_snapshot = entry
            .get("schema")
            .ok_or_else(|| format!("{namespace}: missing schema"))?;
        let schema = schema_from_json(schema_snapshot)
            .map_err(|error| format!("settings {namespace}: {error}"))?;
        let base = entry
            .get("base")
            .filter(|value| !value.is_null())
            .map(data_from_json);
        settings
            .register(
                ctx,
                dsh_settings::settings_namespace(namespace)
                    .map_err(|error| format!("settings namespace: {error}"))?,
                schema,
                dsh_settings::SettingsRegisterOptions {
                    base,
                    ..Default::default()
                },
            )
            .map_err(|error| format!("settings {namespace}: {error}"))?;
    }
    Ok(())
}
