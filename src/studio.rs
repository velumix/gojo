use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use crate::protocol::{ToolCaller, ToolResult};

pub const DEFAULT_TOOL_ATTEMPTS: usize = 5;
pub const DEFAULT_MAX_DEPTH: usize = 25;
pub const MAX_ALLOWED_DEPTH: usize = 25;

static RETRY_DELAY_MS: AtomicU64 = AtomicU64::new(1000);

#[cfg(test)]
#[allow(dead_code)]
pub fn set_retry_delay_ms(ms: u64) {
    RETRY_DELAY_MS.store(ms, Ordering::Relaxed);
}

pub const DEFAULT_SERVICES: &[&str] = &[
    "Workspace",
    "Lighting",
    "ReplicatedFirst",
    "ReplicatedStorage",
    "ServerScriptService",
    "ServerStorage",
    "StarterGui",
    "StarterPack",
    "StarterPlayer",
    "SoundService",
    "Teams",
    "Chat",
    "TextChatService",
    "TestService",
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StudioInfo {
    pub id: String,
    pub name: String,
}

pub fn default_services_vec() -> Vec<String> {
    DEFAULT_SERVICES.iter().map(|s| (*s).to_string()).collect()
}

pub fn call_with_retry(
    caller: &dyn ToolCaller,
    name: &str,
    arguments: Map<String, Value>,
) -> Result<ToolResult, String> {
    let mut last_err = String::new();
    let delay = Duration::from_millis(RETRY_DELAY_MS.load(Ordering::Relaxed));
    for attempt in 0..DEFAULT_TOOL_ATTEMPTS {
        match caller.call_tool(name, arguments.clone()) {
            Ok(res) => return Ok(res),
            Err(err) => {
                last_err = err;
                if attempt + 1 < DEFAULT_TOOL_ATTEMPTS && !delay.is_zero() {
                    thread::sleep(delay);
                }
            }
        }
    }
    Err(last_err)
}

pub fn first_text(result: &ToolResult) -> Result<String, String> {
    for block in &result.content {
        if block.kind == "text" {
            if let Some(t) = &block.text {
                if !t.is_empty() {
                    return Ok(t.clone());
                }
            }
        }
    }
    Err("Studio response was empty".into())
}

#[derive(Deserialize)]
struct StudioListing {
    #[serde(default)]
    studios: Vec<StudioInfo>,
}

pub fn list_studios(caller: &dyn ToolCaller) -> Result<Vec<StudioInfo>, String> {
    let result = call_with_retry(caller, "list_roblox_studios", Map::new())
        .map_err(|e| format!("list Studios: {e}"))?;
    let text = first_text(&result)?;
    let listing: StudioListing =
        serde_json::from_str(&text).map_err(|e| format!("parse Studios: {e}"))?;
    Ok(listing.studios)
}

pub fn resolve_studio(caller: &dyn ToolCaller, requested_id: &str) -> Result<StudioInfo, String> {
    let requested = requested_id.trim();
    let studios = match list_studios(caller) {
        Ok(s) => s,
        Err(err) => {
            if !requested.is_empty() {
                return Ok(StudioInfo {
                    id: requested.into(),
                    name: requested.into(),
                });
            }
            return Err(err);
        }
    };
    if studios.is_empty() {
        return Err("no connected Roblox Studio instances".into());
    }
    if !requested.is_empty() {
        for s in &studios {
            if s.id.eq_ignore_ascii_case(requested) {
                return Ok(s.clone());
            }
        }
        let req_lower = requested.to_ascii_lowercase();
        for s in &studios {
            if s.name.to_ascii_lowercase().contains(&req_lower) {
                return Ok(s.clone());
            }
        }
        return Ok(StudioInfo {
            id: requested.into(),
            name: requested.into(),
        });
    }
    if studios.len() > 1 {
        let names: Vec<String> = studios
            .iter()
            .map(|s| format!("{} ({})", s.name, s.id))
            .collect();
        return Err(format!(
            "studio_id is required when multiple Studios are connected: {}",
            names.join(", ")
        ));
    }
    Ok(studios[0].clone())
}

/// Finds the outermost JSON object in `text` and deserializes it into `T`.
pub fn extract_json<T: DeserializeOwned>(text: &str) -> Result<T, String> {
    let start = text
        .find('{')
        .ok_or_else(|| "Studio response did not contain JSON".to_string())?;
    let end = text
        .rfind('}')
        .ok_or_else(|| "Studio response did not contain JSON".to_string())?;
    if end < start {
        return Err("Studio response did not contain JSON".into());
    }
    serde_json::from_str(&text[start..=end])
        .map_err(|e| format!("parse Studio JSON response: {e} (payload {} bytes)", text.len()))
}

pub fn execute_luau(
    caller: &dyn ToolCaller,
    studio_id: &str,
    datamodel_type: &str,
    code: &str,
) -> Result<ToolResult, String> {
    let mut args = Map::new();
    args.insert("code".into(), Value::String(code.into()));
    args.insert("datamodel_type".into(), Value::String(datamodel_type.into()));
    args.insert("studio_id".into(), Value::String(studio_id.into()));
    call_with_retry(caller, "execute_luau", args)
}

pub fn script_extension(class_name: &str) -> &'static str {
    match class_name {
        "Script" => ".server.luau",
        "LocalScript" => ".client.luau",
        "ModuleScript" => ".luau",
        _ => "",
    }
}

pub fn sanitize_name(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => out.push('_'),
            _ => out.push(ch),
        }
    }
    if out.is_empty() || out == "." || out == ".." {
        "_".into()
    } else {
        out
    }
}

/// Encodes a Rust string as a safe Luau double-quoted string literal.
pub fn luau_quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\r' => out.push_str("\\r"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\{}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub fn arg_string(args: &Map<String, Value>, key: &str) -> Option<String> {
    args.get(key)
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn arg_usize(args: &Map<String, Value>, key: &str) -> Result<Option<usize>, String> {
    let Some(v) = args.get(key) else {
        return Ok(None);
    };
    if let Some(n) = v.as_u64() {
        Ok(Some(n as usize))
    } else if let Some(n) = v.as_i64() {
        if n < 0 {
            Err(format!("{key}: must be non-negative"))
        } else {
            Ok(Some(n as usize))
        }
    } else if let Some(f) = v.as_f64() {
        if f < 0.0 {
            Err(format!("{key}: must be non-negative"))
        } else {
            Ok(Some(f as usize))
        }
    } else {
        Err(format!("{key}: must be an integer"))
    }
}

pub fn arg_bool(args: &Map<String, Value>, key: &str) -> Result<Option<bool>, String> {
    let Some(v) = args.get(key) else {
        return Ok(None);
    };
    v.as_bool()
        .map(Some)
        .ok_or_else(|| format!("{key}: must be a boolean"))
}

pub fn arg_string_vec(args: &Map<String, Value>, key: &str) -> Result<Option<Vec<String>>, String> {
    let Some(v) = args.get(key) else {
        return Ok(None);
    };
    let arr = v
        .as_array()
        .ok_or_else(|| format!("{key}: must be an array of strings"))?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item
            .as_str()
            .ok_or_else(|| format!("{key}: must be an array of strings"))?;
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            out.push(trimmed.to_string());
        }
    }
    Ok(Some(out))
}

pub const LUAU_HEX_ENCODE: &str = r#"local hexDigits = "0123456789abcdef"
local function hexEncode(value)
	local parts = {}
	for index = 1, #value do
		local byte = string.byte(value, index)
		local high = math.floor(byte / 16) + 1
		local low = (byte % 16) + 1
		parts[index] = string.sub(hexDigits, high, high) .. string.sub(hexDigits, low, low)
	end
	return table.concat(parts)
end"#;

pub const LUAU_HEX_DECODE: &str = r#"local function hexDecode(value)
	local parts = {}
	local outIndex = 1
	for index = 1, #value, 2 do
		local byte = tonumber(string.sub(value, index, index + 1), 16) or 0
		parts[outIndex] = string.char(byte)
		outIndex += 1
	end
	return table.concat(parts)
end"#;

pub const LUAU_PATH_HELPERS: &str = r#"local function rootService(instance)
	local cursor = instance
	local depth = 0
	while cursor.Parent and cursor.Parent ~= game do
		cursor = cursor.Parent
		depth += 1
	end
	return cursor.Name, depth
end

local function pathOf(instance)
	local parts = {}
	local cursor = instance
	while cursor and cursor ~= game do
		table.insert(parts, 1, cursor.Name)
		cursor = cursor.Parent
	end
	return parts
end

local function samePath(left, right)
	if #left ~= #right then
		return false
	end
	for index = 1, #left do
		if left[index] ~= right[index] then
			return false
		end
	end
	return true
end"#;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::text_result;

    struct MultiStudioCaller;
    impl ToolCaller for MultiStudioCaller {
        fn call_tool(&self, _: &str, _: Map<String, Value>) -> Result<ToolResult, String> {
            Ok(text_result(
                r#"{"studios":[{"id":"s1","name":"Alpha Place"},{"id":"s2","name":"Beta Place"}]}"#,
                false,
            ))
        }
    }

    #[test]
    fn resolve_studio_multiple_requires_id() {
        let caller = MultiStudioCaller;
        assert!(resolve_studio(&caller, "").is_err());
        let found = resolve_studio(&caller, "beta").unwrap();
        assert_eq!(found.id, "s2");
    }

    #[test]
    fn sanitize_keeps_dots_and_replaces_illegal_chars() {
        assert_eq!(sanitize_name("react@17.3.10"), "react@17.3.10");
        assert_eq!(sanitize_name("a/b:c*d"), "a_b_c_d");
        assert_eq!(sanitize_name(".."), "_");
    }
}
