use chrono::{DateTime, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::protocol::{text_result, ToolCaller, ToolDefinition, ToolHandler, ToolResult};
use crate::pull::{self, PullOptions};
use crate::studio;
use crate::sync::{self, PushOptions, PushResult};

pub const INSPECT_TREE_TOOL: &str = "inspect_place_tree";
pub const SEARCH_TOOL: &str = "search_roblox_scripts";
pub const RUN_FILE_TOOL: &str = "run_luau_file";
pub const SNAPSHOT_TOOL: &str = "snapshot_roblox_scripts";
pub const RESTORE_TOOL: &str = "restore_roblox_scripts";

const SNAPSHOTS_REL_DIR: &str = ".gojo/snapshots";

// ---- Inspect Place Tree ----

#[derive(Debug, Clone)]
pub struct TreeOptions {
    pub studio_id: String,
    pub services: Vec<String>,
    pub max_depth: usize,
    pub max_nodes: usize,
    pub class_filter: Vec<String>,
    pub scripts_only: bool,
}

impl Default for TreeOptions {
    fn default() -> Self {
        Self {
            studio_id: String::new(),
            services: Vec::new(),
            max_depth: 4,
            max_nodes: 500,
            class_filter: Vec::new(),
            scripts_only: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TreeNode {
    pub name: String,
    #[serde(rename = "className")]
    pub class_name: String,
    #[serde(rename = "childCount", default)]
    pub child_count: usize,
    #[serde(default)]
    pub lines: usize,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub children: Vec<TreeNode>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TreeResult {
    #[serde(rename = "studioName", default)]
    pub studio_name: String,
    #[serde(default)]
    pub nodes: Vec<TreeNode>,
    #[serde(rename = "totalNodes", default)]
    pub total_nodes: usize,
    #[serde(default)]
    pub truncated: bool,
    #[serde(rename = "classCounts", default)]
    pub class_counts: BTreeMap<String, usize>,
}

pub fn inspect_place_tree(caller: &dyn ToolCaller, mut opts: TreeOptions) -> Result<TreeResult, String> {
    if opts.max_depth == 0 {
        opts.max_depth = 4;
    }
    opts.max_depth = opts.max_depth.min(studio::MAX_ALLOWED_DEPTH);
    if opts.max_nodes == 0 {
        opts.max_nodes = 500;
    }
    opts.max_nodes = opts.max_nodes.min(5000);
    if opts.services.is_empty() {
        opts.services = studio::default_services_vec();
    }

    let info = studio::resolve_studio(caller, &opts.studio_id)?;
    let services_json = serde_json::to_string(&opts.services).unwrap_or_else(|_| "[]".into());
    let filter_json = serde_json::to_string(&opts.class_filter).unwrap_or_else(|_| "[]".into());

    let code = format!(
        r#"local HttpService = game:GetService("HttpService")
local requested = HttpService:JSONDecode({services_lit})
local classFilter = HttpService:JSONDecode({filter_lit})
local scriptsOnly = {scripts_only}
local maxDepth = {max_depth}
local maxNodes = {max_nodes}
local totalNodes = 0
local truncated = false
local classCounts = {{}}

local function matchesFilter(inst)
	if scriptsOnly then return inst:IsA("LuaSourceContainer") end
	if not classFilter or #classFilter == 0 then return true end
	for _, cls in ipairs(classFilter) do
		if inst.ClassName == cls or inst:IsA(cls) then return true end
	end
	return false
end

local function countLines(src)
	if not src or #src == 0 then return 0 end
	local _, n = string.gsub(src, "\n", "\n")
	return n + 1
end

local function walk(inst, depth)
	local rawChildren = inst:GetChildren()
	local keptChildren = {{}}
	local nodeTruncated = false
	if depth < maxDepth then
		for _, child in ipairs(rawChildren) do
			if totalNodes >= maxNodes then
				truncated = true
				nodeTruncated = true
				break
			end
			local cNode = walk(child, depth + 1)
			if cNode then table.insert(keptChildren, cNode) end
		end
	elseif #rawChildren > 0 then
		nodeTruncated = true
	end
	local selfMatch = (depth == 0) or matchesFilter(inst)
	if not selfMatch and #keptChildren == 0 then return nil end
	totalNodes += 1
	classCounts[inst.ClassName] = (classCounts[inst.ClassName] or 0) + 1
	local node = {{ name = inst.Name, className = inst.ClassName, childCount = #rawChildren }}
	if inst:IsA("LuaSourceContainer") then node.lines = countLines(inst.Source) end
	if nodeTruncated then node.truncated = true end
	if #keptChildren > 0 then node.children = keptChildren end
	return node
end

local roots = {{}}
for _, serviceName in ipairs(requested) do
	if totalNodes >= maxNodes then truncated = true; break end
	local ok, svc = pcall(function() return game:GetService(serviceName) end)
	if not ok or not svc then svc = game:FindFirstChild(serviceName) end
	if svc then
		local node = walk(svc, 0)
		if node and (node.childCount > 0 or not scriptsOnly) then
			table.insert(roots, node)
		end
	end
end

return HttpService:JSONEncode({{
	nodes = roots,
	totalNodes = totalNodes,
	truncated = truncated,
	classCounts = classCounts,
}})"#,
        services_lit = studio::luau_quote(&services_json),
        filter_lit = studio::luau_quote(&filter_json),
        scripts_only = opts.scripts_only,
        max_depth = opts.max_depth,
        max_nodes = opts.max_nodes,
    );

    let resp = studio::execute_luau(caller, &info.id, "Edit", &code)
        .map_err(|e| format!("inspect place tree: {e}"))?;
    let text = studio::first_text(&resp)?;
    let mut payload: TreeResult = studio::extract_json(&text)?;
    payload.studio_name = info.name;
    Ok(payload)
}

pub fn format_tree(res: &TreeResult) -> String {
    let mut b = format!("Place tree for {:?} ({} nodes", res.studio_name, res.total_nodes);
    if res.truncated {
        b.push_str(", truncated");
    }
    b.push_str("):\n");

    fn write_node(b: &mut String, n: &TreeNode, indent: usize) {
        b.push_str(&"  ".repeat(indent));
        b.push_str(&format!("{} [{}", n.name, n.class_name));
        if n.lines > 0 {
            b.push_str(&format!(", {} lines", n.lines));
        }
        b.push(']');
        if n.child_count > 0 {
            b.push_str(&format!(" ({})", n.child_count));
        }
        if n.truncated && n.children.len() < n.child_count {
            b.push_str(" ...");
        }
        b.push('\n');
        for child in &n.children {
            write_node(b, child, indent + 1);
        }
    }

    for root in &res.nodes {
        write_node(&mut b, root, 0);
    }

    if !res.class_counts.is_empty() {
        let mut pairs: Vec<(&String, &usize)> = res.class_counts.iter().collect();
        pairs.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
        let parts: Vec<String> = pairs
            .into_iter()
            .take(12)
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        b.push_str(&format!("\nClasses: {}", parts.join(", ")));
    }
    b.trim_end_matches('\n').to_string()
}

// ---- Search Scripts ----

#[derive(Debug, Clone)]
pub struct SearchOptions {
    pub studio_id: String,
    pub query: String,
    pub services: Vec<String>,
    pub case_sensitive: bool,
    pub use_pattern: bool,
    pub max_results: usize,
    pub max_depth: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchMatch {
    pub path: Vec<String>,
    #[serde(rename = "className")]
    pub class_name: String,
    pub line: usize,
    pub text: String,
}

impl SearchMatch {
    pub fn display_path(&self) -> String {
        self.path.join(".")
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SearchResult {
    #[serde(rename = "studioName", default)]
    pub studio_name: String,
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub matches: Vec<SearchMatch>,
    #[serde(rename = "scriptsScanned", default)]
    pub scripts_scanned: usize,
    #[serde(default)]
    pub truncated: bool,
}

pub fn search_scripts(caller: &dyn ToolCaller, mut opts: SearchOptions) -> Result<SearchResult, String> {
    if opts.query.is_empty() {
        return Err("query is required".into());
    }
    if opts.max_results == 0 {
        opts.max_results = 50;
    }
    opts.max_results = opts.max_results.min(300);
    if opts.max_depth == 0 {
        opts.max_depth = studio::DEFAULT_MAX_DEPTH;
    }
    if opts.services.is_empty() {
        opts.services = studio::default_services_vec();
    }

    let info = studio::resolve_studio(caller, &opts.studio_id)?;
    let services_json = serde_json::to_string(&opts.services).unwrap_or_else(|_| "[]".into());
    let query_json = serde_json::to_string(&opts.query).unwrap_or_else(|_| "\"\"".into());

    let code = format!(
        r#"local HttpService = game:GetService("HttpService")
local requested = HttpService:JSONDecode({services_lit})
local query = HttpService:JSONDecode({query_lit})
local caseSensitive = {case_sensitive}
local usePattern = {use_pattern}
local maxResults = {max_results}
local maxDepth = {max_depth}

{path_helpers}

local function allowed(instance)
	local root, depth = rootService(instance)
	if depth > maxDepth then return false end
	for _, s in ipairs(requested) do
		if root == s then return true end
	end
	return false
end

local needle = caseSensitive and query or string.lower(query)
local matches = {{}}
local scriptsScanned = 0
local truncated = false

for _, inst in ipairs(game:GetDescendants()) do
	if inst:IsA("LuaSourceContainer") and allowed(inst) then
		scriptsScanned += 1
		local src = inst.Source
		local lineNum = 0
		for line in string.gmatch(src .. "\n", "(.-)\n") do
			lineNum += 1
			local hay = caseSensitive and line or string.lower(line)
			local ok, found = pcall(function()
				return string.find(hay, needle, 1, not usePattern) ~= nil
			end)
			if ok and found then
				if #matches >= maxResults then
					truncated = true
					break
				end
				local trimmed = string.gsub(line, "^%s+", "")
				if #trimmed > 180 then
					trimmed = string.sub(trimmed, 1, 180) .. "..."
				end
				table.insert(matches, {{
					path = pathOf(inst),
					className = inst.ClassName,
					line = lineNum,
					text = trimmed,
				}})
			end
		end
		if truncated then break end
	end
end

return HttpService:JSONEncode({{
	matches = matches,
	scriptsScanned = scriptsScanned,
	truncated = truncated,
}})"#,
        services_lit = studio::luau_quote(&services_json),
        query_lit = studio::luau_quote(&query_json),
        case_sensitive = opts.case_sensitive,
        use_pattern = opts.use_pattern,
        max_results = opts.max_results,
        max_depth = opts.max_depth,
        path_helpers = studio::LUAU_PATH_HELPERS,
    );

    let resp = studio::execute_luau(caller, &info.id, "Edit", &code)
        .map_err(|e| format!("search scripts: {e}"))?;
    let text = studio::first_text(&resp)?;
    let mut res: SearchResult = studio::extract_json(&text)?;
    res.studio_name = info.name;
    res.query = opts.query;
    Ok(res)
}

pub fn format_search(res: &SearchResult) -> String {
    let mut b = format!(
        "Search {:?} in Studio {:?}: {} matches across {} scripts",
        res.query,
        res.studio_name,
        res.matches.len(),
        res.scripts_scanned
    );
    if res.truncated {
        b.push_str(" (truncated)");
    }
    for m in &res.matches {
        b.push_str(&format!(
            "\n  {} [{}]:{}: {}",
            m.display_path(),
            m.class_name,
            m.line,
            m.text
        ));
    }
    b
}

// ---- Run Luau File / Code ----

#[derive(Debug, Clone)]
pub struct RunFileOptions {
    pub studio_id: String,
    pub file_path: String,
    pub datamodel_type: String,
}

#[derive(Debug, Clone)]
pub struct RunFileResult {
    pub studio_name: String,
    pub file_path: String,
    pub datamodel_type: String,
    pub output: String,
}

pub fn run_luau_code(
    caller: &dyn ToolCaller,
    studio_id: &str,
    datamodel_type: &str,
    code: &str,
) -> Result<(String, String), String> {
    let dm = if datamodel_type.trim().is_empty() {
        "Edit"
    } else {
        datamodel_type.trim()
    };
    let info = studio::resolve_studio(caller, studio_id)?;
    let resp = studio::execute_luau(caller, &info.id, dm, code)?;
    let parts: Vec<String> = resp
        .content
        .into_iter()
        .filter(|b| b.kind == "text")
        .filter_map(|b| b.text)
        .filter(|t| !t.is_empty())
        .collect();
    Ok((info.name, parts.join("\n")))
}

pub fn run_luau_file(caller: &dyn ToolCaller, opts: RunFileOptions) -> Result<RunFileResult, String> {
    if opts.file_path.trim().is_empty() {
        return Err("file_path is required".into());
    }
    let abs_path = pull::absolute_path(Path::new(&opts.file_path))?;
    let code = fs::read_to_string(&abs_path)
        .map_err(|e| format!("read {}: {e}", abs_path.display()))?;
    let dm = if opts.datamodel_type.trim().is_empty() {
        "Edit".to_string()
    } else {
        opts.datamodel_type.trim().to_string()
    };
    let (studio_name, output) = run_luau_code(caller, &opts.studio_id, &dm, &code)?;
    Ok(RunFileResult {
        studio_name,
        file_path: abs_path.display().to_string(),
        datamodel_type: dm,
        output,
    })
}

pub fn format_run_file(res: &RunFileResult) -> String {
    let mut b = format!(
        "Executed {} in Studio {:?} ({} DataModel)",
        res.file_path, res.studio_name, res.datamodel_type
    );
    if !res.output.trim().is_empty() {
        b.push_str(&format!(":\n{}", res.output));
    } else {
        b.push_str(" (no output)");
    }
    b
}

// ---- Snapshots & Restore ----

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotMetadata {
    pub id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    #[serde(rename = "studioName", default)]
    pub studio_name: String,
    #[serde(rename = "createdAt")]
    pub created_at: DateTime<Utc>,
    #[serde(default)]
    pub scripts: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub services: Vec<String>,
    #[serde(default)]
    pub path: String,
}

#[derive(Debug, Clone)]
pub struct SnapshotOptions {
    pub studio_id: String,
    pub project_dir: String,
    pub label: String,
    pub services: Vec<String>,
    pub max_depth: usize,
}

#[derive(Debug, Clone)]
pub struct RestoreOptions {
    pub studio_id: String,
    pub project_dir: String,
    pub snapshot: String,
    pub services: Vec<String>,
    pub max_depth: usize,
    pub dry_run: bool,
    pub delete: bool,
}

pub fn snapshots_dir(project_dir: &str) -> Result<PathBuf, String> {
    let dir = if project_dir.trim().is_empty() {
        "."
    } else {
        project_dir
    };
    Ok(pull::absolute_path(Path::new(dir))?.join(SNAPSHOTS_REL_DIR))
}

pub fn list_snapshots(project_dir: &str) -> Result<Vec<SnapshotMetadata>, String> {
    let dir = snapshots_dir(project_dir)?;
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    let entries = fs::read_dir(&dir).map_err(|e| e.to_string())?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let id = entry.file_name().to_string_lossy().into_owned();
        let mut meta = SnapshotMetadata {
            id,
            label: String::new(),
            studio_name: String::new(),
            created_at: Utc::now(),
            scripts: 0,
            services: Vec::new(),
            path: path.display().to_string(),
        };
        if let Ok(raw) = fs::read_to_string(path.join("snapshot.json")) {
            if let Ok(parsed) = serde_json::from_str::<SnapshotMetadata>(&raw) {
                meta = parsed;
                meta.path = path.display().to_string();
            }
        }
        out.push(meta);
    }
    out.sort_by(|a, b| b.id.cmp(&a.id));
    Ok(out)
}

pub fn create_snapshot(
    caller: &dyn ToolCaller,
    opts: SnapshotOptions,
) -> Result<SnapshotMetadata, String> {
    let dir = snapshots_dir(&opts.project_dir)?;
    let now = Utc::now();
    let mut id = now.format("%Y%m%d-%H%M%S").to_string();
    let re = Regex::new(r"[^a-zA-Z0-9_-]+").unwrap();
    let clean_label = re
        .replace_all(opts.label.trim(), "-")
        .trim_matches('-')
        .to_string();
    if !clean_label.is_empty() {
        let short = if clean_label.len() > 40 {
            &clean_label[..40]
        } else {
            &clean_label
        };
        id = format!("{id}-{short}");
    }

    let snap_path = dir.join(&id);
    let pull_res = pull::pull(
        caller,
        PullOptions {
            studio_id: opts.studio_id,
            output_dir: snap_path.display().to_string(),
            services: opts.services.clone(),
            max_depth: opts.max_depth,
            write_rojo_project: false,
            write_sourcemap: false,
            write_metadata: true,
        },
    )?;

    let meta = SnapshotMetadata {
        id,
        label: opts.label.trim().to_string(),
        studio_name: pull_res.studio_name,
        created_at: now,
        scripts: pull_res.scripts,
        services: opts.services,
        path: snap_path.display().to_string(),
    };

    let mut raw = serde_json::to_vec_pretty(&meta).map_err(|e| e.to_string())?;
    raw.push(b'\n');
    fs::write(snap_path.join("snapshot.json"), raw)
        .map_err(|e| format!("write snapshot.json: {e}"))?;
    Ok(meta)
}

pub fn restore_snapshot(
    caller: &dyn ToolCaller,
    opts: RestoreOptions,
) -> Result<(PushResult, SnapshotMetadata), String> {
    let snaps = list_snapshots(&opts.project_dir)?;
    if snaps.is_empty() {
        return Err(format!("no snapshots found under {SNAPSHOTS_REL_DIR}"));
    }
    let target = opts.snapshot.trim();
    let wanted = if target.is_empty() || target.eq_ignore_ascii_case("latest") {
        snaps[0].id.clone()
    } else {
        target.to_string()
    };
    let chosen = snaps
        .into_iter()
        .find(|s| s.id == wanted || s.label.eq_ignore_ascii_case(&wanted))
        .ok_or_else(|| format!("snapshot {wanted:?} not found"))?;

    let push_res = sync::push(
        caller,
        PushOptions {
            studio_id: opts.studio_id,
            project_dir: chosen.path.clone(),
            services: opts.services,
            paths: Vec::new(),
            max_depth: opts.max_depth,
            dry_run: opts.dry_run,
            delete: opts.delete,
            force: false,
        },
    )?;
    Ok((push_res, chosen))
}

pub fn format_snapshots_list(snaps: &[SnapshotMetadata]) -> String {
    if snaps.is_empty() {
        return "No snapshots found.".into();
    }
    let mut b = format!("Found {} snapshot(s):", snaps.len());
    for s in snaps {
        b.push_str(&format!(
            "\n  {} — {} scripts from {:?}",
            s.id, s.scripts, s.studio_name
        ));
        if !s.label.is_empty() {
            b.push_str(&format!(" (label: {})", s.label));
        }
    }
    b
}

// ---- MCP ToolHandler for the 5 toolkit tools ----

pub struct StudioToolsHandler {
    caller: Arc<dyn ToolCaller>,
}

impl StudioToolsHandler {
    pub fn new(caller: Arc<dyn ToolCaller>) -> Self {
        Self { caller }
    }
}

impl ToolHandler for StudioToolsHandler {
    fn handles(&self, name: &str) -> bool {
        matches!(
            name,
            INSPECT_TREE_TOOL | SEARCH_TOOL | RUN_FILE_TOOL | SNAPSHOT_TOOL | RESTORE_TOOL
        )
    }

    fn definitions(&self) -> Vec<ToolDefinition> {
        vec![
            ToolDefinition {
                name: INSPECT_TREE_TOOL.into(),
                description: Some("Return a compact indented Roblox Studio hierarchy tree with class names, child counts, script line counts, and class histogram.".into()),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "studio_id": { "type": "string" },
                        "services": { "type": "array", "items": { "type": "string" } },
                        "max_depth": { "type": "integer", "minimum": 1, "maximum": studio::MAX_ALLOWED_DEPTH },
                        "max_nodes": { "type": "integer", "minimum": 1, "maximum": 5000 },
                        "class_filter": { "type": "array", "items": { "type": "string" } },
                        "scripts_only": { "type": "boolean" }
                    }
                }),
                annotations: Some(json!({ "title": "Inspect Place Tree", "readOnlyHint": true })),
            },
            ToolDefinition {
                name: SEARCH_TOOL.into(),
                description: Some("Search across all Roblox Studio scripts directly inside Studio without pulling the whole place first.".into()),
                input_schema: json!({
                    "type": "object",
                    "required": ["query"],
                    "properties": {
                        "query": { "type": "string" },
                        "studio_id": { "type": "string" },
                        "services": { "type": "array", "items": { "type": "string" } },
                        "case_sensitive": { "type": "boolean" },
                        "pattern": { "type": "boolean" },
                        "max_results": { "type": "integer", "minimum": 1, "maximum": 300 },
                        "max_depth": { "type": "integer", "minimum": 1, "maximum": studio::MAX_ALLOWED_DEPTH }
                    }
                }),
                annotations: Some(json!({ "title": "Search Roblox Scripts", "readOnlyHint": true })),
            },
            ToolDefinition {
                name: RUN_FILE_TOOL.into(),
                description: Some("Execute a local .luau or .lua file from disk inside Roblox Studio (Edit or Play DataModel).".into()),
                input_schema: json!({
                    "type": "object",
                    "required": ["file_path"],
                    "properties": {
                        "file_path": { "type": "string" },
                        "datamodel_type": { "type": "string", "enum": ["Edit", "Play"] },
                        "studio_id": { "type": "string" }
                    }
                }),
                annotations: Some(json!({ "title": "Run Local Luau File", "readOnlyHint": false })),
            },
            ToolDefinition {
                name: SNAPSHOT_TOOL.into(),
                description: Some("Save a timestamped backup snapshot of Studio scripts under .gojo/snapshots/ or list existing snapshots.".into()),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "project_dir": { "type": "string" },
                        "label": { "type": "string" },
                        "list_only": { "type": "boolean" },
                        "services": { "type": "array", "items": { "type": "string" } },
                        "max_depth": { "type": "integer", "minimum": 1, "maximum": studio::MAX_ALLOWED_DEPTH },
                        "studio_id": { "type": "string" }
                    }
                }),
                annotations: Some(json!({ "title": "Snapshot Roblox Scripts", "readOnlyHint": false })),
            },
            ToolDefinition {
                name: RESTORE_TOOL.into(),
                description: Some("Restore a saved Gojo snapshot (latest, ID, or label) back into Roblox Studio with dry_run preview and Ctrl+Z undo.".into()),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "project_dir": { "type": "string" },
                        "snapshot": { "type": "string" },
                        "dry_run": { "type": "boolean" },
                        "delete": { "type": "boolean" },
                        "services": { "type": "array", "items": { "type": "string" } },
                        "studio_id": { "type": "string" }
                    }
                }),
                annotations: Some(json!({ "title": "Restore Roblox Snapshot", "readOnlyHint": false })),
            },
        ]
    }

    fn call(&self, name: &str, arguments: &Map<String, Value>) -> Result<ToolResult, String> {
        match name {
            INSPECT_TREE_TOOL => {
                let res = inspect_place_tree(
                    self.caller.as_ref(),
                    TreeOptions {
                        studio_id: studio::arg_string(arguments, "studio_id").unwrap_or_default(),
                        services: studio::arg_string_vec(arguments, "services")?.unwrap_or_default(),
                        max_depth: studio::arg_usize(arguments, "max_depth")?.unwrap_or(4),
                        max_nodes: studio::arg_usize(arguments, "max_nodes")?.unwrap_or(500),
                        class_filter: studio::arg_string_vec(arguments, "class_filter")?
                            .unwrap_or_default(),
                        scripts_only: studio::arg_bool(arguments, "scripts_only")?.unwrap_or(false),
                    },
                )?;
                Ok(text_result(format_tree(&res), false))
            }
            SEARCH_TOOL => {
                let query = studio::arg_string(arguments, "query")
                    .ok_or_else(|| "query is required".to_string())?;
                let res = search_scripts(
                    self.caller.as_ref(),
                    SearchOptions {
                        studio_id: studio::arg_string(arguments, "studio_id").unwrap_or_default(),
                        query,
                        services: studio::arg_string_vec(arguments, "services")?.unwrap_or_default(),
                        case_sensitive: studio::arg_bool(arguments, "case_sensitive")?
                            .unwrap_or(false),
                        use_pattern: studio::arg_bool(arguments, "pattern")?.unwrap_or(false),
                        max_results: studio::arg_usize(arguments, "max_results")?.unwrap_or(50),
                        max_depth: studio::arg_usize(arguments, "max_depth")?
                            .unwrap_or(studio::DEFAULT_MAX_DEPTH),
                    },
                )?;
                Ok(text_result(format_search(&res), false))
            }
            RUN_FILE_TOOL => {
                let file_path = studio::arg_string(arguments, "file_path")
                    .ok_or_else(|| "file_path is required".to_string())?;
                let res = run_luau_file(
                    self.caller.as_ref(),
                    RunFileOptions {
                        studio_id: studio::arg_string(arguments, "studio_id").unwrap_or_default(),
                        file_path,
                        datamodel_type: studio::arg_string(arguments, "datamodel_type")
                            .unwrap_or_else(|| "Edit".into()),
                    },
                )?;
                Ok(text_result(format_run_file(&res), false))
            }
            SNAPSHOT_TOOL => {
                let project_dir = studio::arg_string(arguments, "project_dir")
                    .unwrap_or_else(|| ".".into());
                if studio::arg_bool(arguments, "list_only")?.unwrap_or(false) {
                    let snaps = list_snapshots(&project_dir)?;
                    return Ok(text_result(format_snapshots_list(&snaps), false));
                }
                let meta = create_snapshot(
                    self.caller.as_ref(),
                    SnapshotOptions {
                        studio_id: studio::arg_string(arguments, "studio_id").unwrap_or_default(),
                        project_dir,
                        label: studio::arg_string(arguments, "label").unwrap_or_default(),
                        services: studio::arg_string_vec(arguments, "services")?.unwrap_or_default(),
                        max_depth: studio::arg_usize(arguments, "max_depth")?
                            .unwrap_or(studio::DEFAULT_MAX_DEPTH),
                    },
                )?;
                Ok(text_result(
                    format!(
                        "Saved snapshot {} ({} scripts from {:?}) at {}",
                        meta.id, meta.scripts, meta.studio_name, meta.path
                    ),
                    false,
                ))
            }
            RESTORE_TOOL => {
                let (push_res, meta) = restore_snapshot(
                    self.caller.as_ref(),
                    RestoreOptions {
                        studio_id: studio::arg_string(arguments, "studio_id").unwrap_or_default(),
                        project_dir: studio::arg_string(arguments, "project_dir")
                            .unwrap_or_else(|| ".".into()),
                        snapshot: studio::arg_string(arguments, "snapshot")
                            .unwrap_or_else(|| "latest".into()),
                        services: studio::arg_string_vec(arguments, "services")?.unwrap_or_default(),
                        max_depth: studio::DEFAULT_MAX_DEPTH,
                        dry_run: studio::arg_bool(arguments, "dry_run")?.unwrap_or(false),
                        delete: studio::arg_bool(arguments, "delete")?.unwrap_or(false),
                    },
                )?;
                Ok(text_result(
                    format!("Snapshot {}:\n{}", meta.id, sync::format_push(&push_res)),
                    false,
                ))
            }
            _ => Err(format!("unknown studio tool: {name}")),
        }
    }
}
