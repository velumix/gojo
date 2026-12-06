use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientFormat {
    Json,
    Toml,
}

#[derive(Debug, Clone)]
pub struct ClientTarget {
    pub id: String,
    pub name: String,
    pub config_path: PathBuf,
    pub format: ClientFormat,
    pub exists: bool,
    pub dir_exists: bool,
    pub configured: bool,
    pub current_cmd: String,
}

#[derive(Debug, Clone)]
pub struct ConfigureResult {
    pub target: ClientTarget,
    pub action: String,
    pub backup: String,
    pub message: String,
}

pub fn default_clients() -> Vec<ClientTarget> {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from);
    let app_data = std::env::var_os("APPDATA").map(PathBuf::from);

    let mut targets = Vec::new();
    let mut add = |id: &str, name: &str, path: PathBuf, format: ClientFormat| {
        let mut t = ClientTarget {
            id: id.into(),
            name: name.into(),
            config_path: path,
            format,
            exists: false,
            dir_exists: false,
            configured: false,
            current_cmd: String::new(),
        };
        inspect_client(&mut t);
        targets.push(t);
    };

    if let Some(ad) = app_data {
        add(
            "claude-desktop",
            "Claude Desktop",
            ad.join("Claude").join("claude_desktop_config.json"),
            ClientFormat::Json,
        );
    }
    if let Some(h) = home {
        add("claude-code", "Claude Code", h.join(".claude.json"), ClientFormat::Json);
        add("cursor", "Cursor", h.join(".cursor").join("mcp.json"), ClientFormat::Json);
        add(
            "windsurf",
            "Windsurf",
            h.join(".codeium").join("windsurf").join("mcp_config.json"),
            ClientFormat::Json,
        );
        add(
            "antigravity",
            "Antigravity",
            h.join(".gemini").join("antigravity").join("mcp_config.json"),
            ClientFormat::Json,
        );
        add(
            "codex",
            "Codex CLI",
            h.join(".codex").join("config.toml"),
            ClientFormat::Toml,
        );
    }
    targets
}

pub fn inspect_client(t: &mut ClientTarget) {
    if let Some(parent) = t.config_path.parent() {
        t.dir_exists = parent.is_dir();
    }
    let Ok(data) = fs::read_to_string(&t.config_path) else {
        return;
    };
    t.exists = true;

    match t.format {
        ClientFormat::Json => {
            let Ok(root) = serde_json::from_str::<Value>(&data) else {
                return;
            };
            let Some(servers) = root.get("mcpServers").and_then(|v| v.as_object()) else {
                return;
            };
            for (k, val) in servers {
                if k.eq_ignore_ascii_case("gojo") {
                    t.configured = true;
                    if let Some(cmd) = val.get("command").and_then(|v| v.as_str()) {
                        t.current_cmd = cmd.to_string();
                    }
                    return;
                }
            }
        }
        ClientFormat::Toml => {
            let re = Regex::new(r"(?im)^\s*\[mcp_servers\.gojo\]\s*$").unwrap();
            if let Some(m) = re.find(&data) {
                t.configured = true;
                let rest = &data[m.end()..];
                let next_re = Regex::new(r"(?m)^\s*\[").unwrap();
                let section = match next_re.find(rest) {
                    Some(nm) => &rest[..nm.start()],
                    None => rest,
                };
                let cmd_re = Regex::new(r#"(?m)^\s*command\s*=\s*"([^"]*)""#).unwrap();
                if let Some(caps) = cmd_re.captures(section) {
                    t.current_cmd = caps[1].replace("\\\\", "\\");
                }
            }
        }
    }
}

pub fn configure_clients(
    clients: &[ClientTarget],
    selector: &str,
    gojo_path: &str,
    dry_run: bool,
) -> Result<Vec<ConfigureResult>, String> {
    let resolved_path = if gojo_path.trim().is_empty() {
        std::env::current_exe()
            .map_err(|e| format!("resolve gojo executable: {e}"))?
            .display()
            .to_string()
    } else {
        gojo_path.to_string()
    };

    let sel = selector.trim().to_ascii_lowercase();
    let sel = if sel.is_empty() { "auto" } else { sel.as_str() };

    let wanted: Vec<&ClientTarget> = match sel {
        "all" => clients.iter().collect(),
        "auto" => clients
            .iter()
            .filter(|c| c.exists || c.dir_exists)
            .collect(),
        other => {
            let mut req = HashSet::new();
            for tok in other.split(',') {
                let t = tok.trim();
                if !t.is_empty() {
                    req.insert(t.to_string());
                    if t == "claude" {
                        req.insert("claude-desktop".into());
                        req.insert("claude-code".into());
                    }
                }
            }
            let matched: Vec<&ClientTarget> = clients
                .iter()
                .filter(|c| req.contains(&c.id.to_ascii_lowercase()))
                .collect();
            if matched.is_empty() {
                let known: Vec<&str> = clients.iter().map(|c| c.id.as_str()).collect();
                return Err(format!(
                    "no matching MCP client {other:?} (valid: auto, all, {})",
                    known.join(", ")
                ));
            }
            matched
        }
    };

    let mut results = Vec::new();
    for target in wanted {
        match configure_one(target, &resolved_path, dry_run) {
            Ok(res) => results.push(res),
            Err(err) => results.push(ConfigureResult {
                target: target.clone(),
                action: "error".into(),
                backup: String::new(),
                message: err,
            }),
        }
    }
    Ok(results)
}

fn configure_one(
    target: &ClientTarget,
    gojo_path: &str,
    dry_run: bool,
) -> Result<ConfigureResult, String> {
    if target.configured
        && normalize_path_cmp(&target.current_cmd) == normalize_path_cmp(gojo_path)
    {
        return Ok(ConfigureResult {
            target: target.clone(),
            action: "unchanged".into(),
            backup: String::new(),
            message: format!("already configured with {gojo_path}"),
        });
    }

    let updated = match target.format {
        ClientFormat::Json => merge_json_config(&target.config_path, gojo_path)?,
        ClientFormat::Toml => merge_toml_config(&target.config_path, gojo_path)?,
    };

    if dry_run {
        return Ok(ConfigureResult {
            target: target.clone(),
            action: if target.exists {
                "would_update"
            } else {
                "would_create"
            }
            .into(),
            backup: String::new(),
            message: target.config_path.display().to_string(),
        });
    }

    if let Some(parent) = target.config_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create config directory: {e}"))?;
    }

    let mut backup = String::new();
    if target.exists {
        if let Ok(existing) = fs::read(&target.config_path) {
            let bak = PathBuf::from(format!("{}.gojo.bak", target.config_path.display()));
            if fs::write(&bak, existing).is_ok() {
                backup = bak.display().to_string();
            }
        }
    }

    fs::write(&target.config_path, updated)
        .map_err(|e| format!("write {}: {e}", target.config_path.display()))?;

    Ok(ConfigureResult {
        target: target.clone(),
        action: if target.exists { "updated" } else { "created" }.into(),
        backup,
        message: target.config_path.display().to_string(),
    })
}

fn merge_json_config(path: &Path, gojo_path: &str) -> Result<Vec<u8>, String> {
    let mut root = Map::new();
    if let Ok(raw) = fs::read_to_string(path) {
        if !raw.trim().is_empty() {
            let parsed: Value = serde_json::from_str(&raw)
                .map_err(|e| format!("parse existing JSON {}: {e}", path.display()))?;
            if let Value::Object(map) = parsed {
                root = map;
            }
        }
    }
    let servers = root
        .entry("mcpServers".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    if !servers.is_object() {
        *servers = Value::Object(Map::new());
    }
    if let Some(map) = servers.as_object_mut() {
        map.insert("Gojo".into(), json!({ "command": gojo_path }));
    }
    let mut out = serde_json::to_vec_pretty(&Value::Object(root)).map_err(|e| e.to_string())?;
    out.push(b'\n');
    Ok(out)
}

fn merge_toml_config(path: &Path, gojo_path: &str) -> Result<Vec<u8>, String> {
    let escaped = gojo_path.replace('\\', "\\\\");
    let block = format!("[mcp_servers.Gojo]\ncommand = \"{escaped}\"\n");
    let text = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(block.into_bytes()),
        Err(e) => return Err(e.to_string()),
    };
    let re = Regex::new(r"(?ims)^\s*\[mcp_servers\.gojo\]\s*\r?\n(?:[^\[]*)").unwrap();
    if re.is_match(&text) {
        let updated = re.replace(&text, format!("{block}\n"));
        return Ok(format!("{}\n", updated.trim_end_matches(['\r', '\n'])).into_bytes());
    }
    let trimmed = text.trim_end_matches(['\r', '\n']);
    if trimmed.is_empty() {
        Ok(block.into_bytes())
    } else {
        Ok(format!("{trimmed}\n\n{block}").into_bytes())
    }
}

fn normalize_path_cmp(s: &str) -> String {
    s.trim().replace('/', "\\").to_ascii_lowercase()
}

pub fn mcp_config_snippet(gojo_path: &str) -> String {
    let val = json!({
        "mcpServers": {
            "Gojo": {
                "command": gojo_path
            }
        }
    });
    serde_json::to_string_pretty(&val).unwrap_or_default()
}

pub fn format_results(results: &[ConfigureResult], gojo_path: &str) -> String {
    if results.is_empty() {
        return format!(
            "No existing MCP client configs detected. Run `gojo --setup all` or copy this snippet:\n\n{}",
            mcp_config_snippet(gojo_path)
        );
    }
    let mut b = format!("Gojo MCP setup (command: {gojo_path}):\n");
    for r in results {
        b.push_str(&format!(
            "  [{}] {} — {}",
            r.action.to_ascii_uppercase(),
            r.target.name,
            r.message
        ));
        if !r.backup.is_empty() {
            let base = Path::new(&r.backup)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| r.backup.clone());
            b.push_str(&format!(" (backup: {base})"));
        }
        b.push('\n');
    }
    b.trim_end_matches('\n').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configure_preserves_existing_servers_and_is_idempotent() {
        let dir = std::env::temp_dir().join(format!("gojo-setup-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let cfg = dir.join("mcp.json");
        fs::write(&cfg, r#"{"mcpServers":{"Other":{"command":"other.exe"}}}"#).unwrap();

        let mut target = ClientTarget {
            id: "cursor".into(),
            name: "Cursor".into(),
            config_path: cfg.clone(),
            format: ClientFormat::Json,
            exists: false,
            dir_exists: false,
            configured: false,
            current_cmd: String::new(),
        };
        inspect_client(&mut target);
        assert!(target.exists);
        assert!(!target.configured);

        let gojo_cmd = r"C:\Apps\Gojo\gojo.exe";
        let res1 = configure_clients(&[target.clone()], "cursor", gojo_cmd, false).unwrap();
        assert_eq!(res1[0].action, "updated");

        let parsed: Value = serde_json::from_str(&fs::read_to_string(&cfg).unwrap()).unwrap();
        assert!(parsed["mcpServers"]["Other"].is_object());
        assert_eq!(parsed["mcpServers"]["Gojo"]["command"], gojo_cmd);

        inspect_client(&mut target);
        assert!(target.configured);
        let res2 = configure_clients(&[target], "cursor", gojo_cmd, false).unwrap();
        assert_eq!(res2[0].action, "unchanged");

        let _ = fs::remove_dir_all(&dir);
    }
}
