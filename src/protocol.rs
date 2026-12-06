use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::HashSet;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub jsonrpc: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContentBlock {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ToolResult {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub content: Vec<ContentBlock>,
    #[serde(rename = "isError", default, skip_serializing_if = "is_false")]
    pub is_error: bool,
}

fn is_false(v: &bool) -> bool {
    !*v
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDefinition {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(rename = "inputSchema")]
    pub input_schema: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub annotations: Option<Value>,
}

pub trait ToolCaller: Send + Sync {
    fn call_tool(&self, name: &str, arguments: Map<String, Value>) -> Result<ToolResult, String>;
}

pub trait ToolHandler: Send + Sync {
    fn handles(&self, name: &str) -> bool;
    fn definitions(&self) -> Vec<ToolDefinition>;
    fn call(&self, name: &str, arguments: &Map<String, Value>) -> Result<ToolResult, String>;
}

pub fn text_result(text: impl Into<String>, is_error: bool) -> ToolResult {
    ToolResult {
        content: vec![ContentBlock {
            kind: "text".into(),
            text: Some(text.into()),
        }],
        is_error,
    }
}

/// Canonical string key for a JSON-RPC request ID (numeric or string).
/// Returns None for missing/null IDs (notifications).
pub fn id_key(id: Option<&Value>) -> Option<String> {
    let v = id?;
    match v {
        Value::Null => None,
        Value::String(s) => Some(format!("s:{s}")),
        Value::Number(n) => Some(format!("n:{n}")),
        other => Some(format!("r:{other}")),
    }
}

pub fn same_id(a: Option<&Value>, b: Option<&Value>) -> bool {
    match (id_key(a), id_key(b)) {
        (Some(ka), Some(kb)) => ka == kb,
        _ => false,
    }
}

pub struct Registry {
    handlers: Vec<Box<dyn ToolHandler>>,
}

impl Registry {
    pub fn new(handlers: Vec<Box<dyn ToolHandler>>) -> Self {
        Self { handlers }
    }
}

impl ToolHandler for Registry {
    fn handles(&self, name: &str) -> bool {
        self.handlers.iter().any(|h| h.handles(name))
    }

    fn definitions(&self) -> Vec<ToolDefinition> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for h in &self.handlers {
            for def in h.definitions() {
                if seen.insert(def.name.clone()) {
                    out.push(def);
                }
            }
        }
        out
    }

    fn call(&self, name: &str, arguments: &Map<String, Value>) -> Result<ToolResult, String> {
        for h in &self.handlers {
            if h.handles(name) {
                return h.call(name, arguments);
            }
        }
        Err(format!("unknown Gojo tool: {name}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn id_key_and_same_id_handle_numeric_and_string() {
        assert_eq!(id_key(Some(&json!(1))), Some("n:1".into()));
        assert_eq!(id_key(Some(&json!("req-1"))), Some("s:req-1".into()));
        assert_eq!(id_key(Some(&Value::Null)), None);
        assert_eq!(id_key(None), None);
        assert!(same_id(Some(&json!(42)), Some(&json!(42))));
        assert!(same_id(Some(&json!("a")), Some(&json!("a"))));
        assert!(!same_id(Some(&json!(42)), Some(&json!("42"))));
        assert!(!same_id(None, None));
    }

    struct StubHandler(&'static str);
    impl ToolHandler for StubHandler {
        fn handles(&self, name: &str) -> bool {
            name == self.0
        }
        fn definitions(&self) -> Vec<ToolDefinition> {
            vec![ToolDefinition {
                name: self.0.into(),
                description: None,
                input_schema: json!({"type": "object"}),
                annotations: None,
            }]
        }
        fn call(&self, name: &str, _: &Map<String, Value>) -> Result<ToolResult, String> {
            Ok(text_result(format!("called:{name}"), false))
        }
    }

    #[test]
    fn registry_routes_and_deduplicates() {
        let reg = Registry::new(vec![
            Box::new(StubHandler("a")),
            Box::new(StubHandler("a")),
            Box::new(StubHandler("b")),
        ]);
        assert_eq!(reg.definitions().len(), 2);
        assert!(reg.handles("b"));
        assert!(!reg.handles("c"));
        let res = reg.call("b", &Map::new()).unwrap();
        assert_eq!(res.content[0].text.as_deref(), Some("called:b"));
    }
}
