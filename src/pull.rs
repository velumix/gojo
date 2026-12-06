use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::protocol::{text_result, ToolCaller, ToolDefinition, ToolHandler, ToolResult};
use crate::studio;

pub const TOOL_NAME: &str = "pull_roblox_scripts";
const BULK_CHUNK_SIZE: usize = 50;
const MIN_CHUNK_SIZE: usize = 1;
const MAX_PAYLOAD_SIZE: usize = 90_000;
const SOURCE_CHUNK_SIZE: usize = 40_000;

#[derive(Debug, Clone)]
pub struct PullOptions {
    pub studio_id: String,
    pub output_dir: String,
    pub services: Vec<String>,
    pub max_depth: usize,
    pub write_rojo_project: bool,
    pub write_sourcemap: bool,
    pub write_metadata: bool,
}

impl Default for PullOptions {
    fn default() -> Self {
        Self {
            studio_id: String::new(),
            output_dir: "roblox-place".into(),
            services: Vec::new(),
            max_depth: studio::DEFAULT_MAX_DEPTH,
            write_rojo_project: true,
            write_sourcemap: true,
            write_metadata: true,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct PullResult {
    pub studio_name: String,
    pub output_dir: String,
    pub scripts: usize,
    pub metadata_files: usize,
    pub sourcemap_nodes: usize,
    pub rojo_project: bool,
    pub skipped: usize,
    pub failed: usize,
    pub chunks: usize,
    pub collisions: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScriptFile {
    #[serde(rename = "className")]
    pub class_name: String,
    pub path: Vec<String>,
    #[serde(default)]
    pub source: String,
    #[serde(rename = "hasChildren", default)]
    pub has_children: bool,
    #[serde(rename = "sourceOffset", default)]
    pub source_offset: usize,
    #[serde(rename = "sourceLength", default)]
    pub source_length: usize,
    #[serde(default)]
    pub complete: bool,
    #[serde(default)]
    pub encoding: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(rename = "runContext", default, skip_serializing_if = "Option::is_none")]
    pub run_context: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attributes: Option<BTreeMap<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
}

impl ScriptFile {
    pub fn display_path(&self) -> String {
        self.path.join(".")
    }

    pub fn key(&self) -> String {
        format!("{}\0{}", self.path.join("\0"), self.class_name)
    }

    pub fn to_meta(&self) -> Option<ScriptMeta> {
        let mut props = BTreeMap::new();
        if let Some(false) = self.enabled {
            props.insert("Enabled".into(), Value::Bool(false));
        }
        if let Some(rc) = &self.run_context {
            if !rc.is_empty() && rc != "Legacy" && self.class_name == "Script" {
                props.insert("RunContext".into(), Value::String(rc.clone()));
            }
        }
        let attributes = self
            .attributes
            .as_ref()
            .filter(|m| !m.is_empty())
            .cloned();
        let mut tags = self.tags.as_ref().filter(|t| !t.is_empty()).cloned();
        if let Some(ref mut t) = tags {
            t.sort();
        }
        let properties = if props.is_empty() { None } else { Some(props) };
        if properties.is_none() && attributes.is_none() && tags.is_none() {
            None
        } else {
            Some(ScriptMeta {
                properties,
                attributes,
                tags,
            })
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ScriptMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub properties: Option<BTreeMap<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attributes: Option<BTreeMap<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
struct BulkResponse {
    #[serde(default)]
    total: usize,
    #[allow(dead_code)]
    #[serde(default)]
    offset: usize,
    #[serde(default)]
    scripts: Vec<ScriptFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SourcemapNode {
    name: String,
    #[serde(rename = "className")]
    class_name: String,
    #[serde(rename = "filePaths", default, skip_serializing_if = "Vec::is_empty")]
    file_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    children: Vec<SourcemapNode>,
}

pub struct PullTool {
    caller: Arc<dyn ToolCaller>,
}

impl PullTool {
    pub fn new(caller: Arc<dyn ToolCaller>) -> Self {
        Self { caller }
    }
}

impl ToolHandler for PullTool {
    fn handles(&self, name: &str) -> bool {
        name == TOOL_NAME
    }

    fn definitions(&self) -> Vec<ToolDefinition> {
        vec![ToolDefinition {
            name: TOOL_NAME.into(),
            description: Some(
                "Pull Roblox Script, LocalScript, and ModuleScript sources from Studio in bulk into a local Gojo project. \
                 Writes mapped .luau files under src/, place.json, Rojo-compatible default.project.json, luau-lsp sourcemap.json, \
                 and *.meta.json files for non-default script Enabled/RunContext/Attributes/Tags."
                    .into(),
            ),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "studio_id": { "type": "string", "description": "Roblox Studio id or name substring." },
                    "output_dir": { "type": "string", "description": "Local destination directory. Defaults to ./roblox-place." },
                    "services": { "type": "array", "items": { "type": "string" }, "description": "Optional service names to pull." },
                    "max_depth": { "type": "integer", "minimum": 1, "maximum": studio::MAX_ALLOWED_DEPTH },
                    "rojo_project": { "type": "boolean", "description": "Generate default.project.json (default true)." },
                    "sourcemap": { "type": "boolean", "description": "Generate sourcemap.json (default true)." },
                    "metadata": { "type": "boolean", "description": "Generate *.meta.json (default true)." }
                }
            }),
            annotations: Some(json!({
                "title": "Pull Roblox Scripts",
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            })),
        }]
    }

    fn call(&self, name: &str, arguments: &Map<String, Value>) -> Result<ToolResult, String> {
        if !self.handles(name) {
            return Err(format!("unknown Gojo tool: {name}"));
        }
        let opts = PullOptions {
            studio_id: studio::arg_string(arguments, "studio_id").unwrap_or_default(),
            output_dir: studio::arg_string(arguments, "output_dir")
                .unwrap_or_else(|| "roblox-place".into()),
            services: studio::arg_string_vec(arguments, "services")?.unwrap_or_default(),
            max_depth: studio::arg_usize(arguments, "max_depth")?
                .unwrap_or(studio::DEFAULT_MAX_DEPTH),
            write_rojo_project: studio::arg_bool(arguments, "rojo_project")?.unwrap_or(true),
            write_sourcemap: studio::arg_bool(arguments, "sourcemap")?.unwrap_or(true),
            write_metadata: studio::arg_bool(arguments, "metadata")?.unwrap_or(true),
        };
        let res = pull(self.caller.as_ref(), opts)?;
        Ok(text_result(format_result(&res), false))
    }
}

pub fn fetch_studio_scripts(
    caller: &dyn ToolCaller,
    studio_id: &str,
    services: &[String],
    max_depth: usize,
) -> Result<(Vec<ScriptFile>, usize, usize), String> {
    let max_depth = if max_depth == 0 {
        studio::DEFAULT_MAX_DEPTH
    } else {
        max_depth
    };
    if !(1..=studio::MAX_ALLOWED_DEPTH).contains(&max_depth) {
        return Err(format!(
            "max_depth must be between 1 and {}",
            studio::MAX_ALLOWED_DEPTH
        ));
    }
    let services: Vec<String> = if services.is_empty() {
        studio::default_services_vec()
    } else {
        services.to_vec()
    };

    let mut files_by_key: HashMap<String, ScriptFile> = HashMap::new();
    let mut offset = 0usize;
    let mut chunks = 0usize;
    let mut skipped = 0usize;

    loop {
        let chunk = read_bulk_chunk(caller, studio_id, &services, max_depth, offset)?;
        chunks += 1;
        let count = chunk.scripts.len();
        for mut file in chunk.scripts {
            decode_source(&mut file)
                .map_err(|e| format!("decode source {}: {e}", file.display_path()))?;
            if !file.path.is_empty() && !studio::script_extension(&file.class_name).is_empty() {
                files_by_key.insert(file.key(), file);
            } else {
                skipped += 1;
            }
        }
        if count == 0 || offset + count >= chunk.total {
            break;
        }
        offset += count;
    }

    complete_sources(caller, studio_id, &mut files_by_key)?;

    let mut files: Vec<ScriptFile> = files_by_key.into_values().collect();
    files.sort_by(|a, b| {
        a.display_path()
            .cmp(&b.display_path())
            .then_with(|| a.class_name.cmp(&b.class_name))
    });
    Ok((files, skipped, chunks))
}

pub fn pull(caller: &dyn ToolCaller, mut options: PullOptions) -> Result<PullResult, String> {
    if options.max_depth == 0 {
        options.max_depth = studio::DEFAULT_MAX_DEPTH;
    }
    if !(1..=studio::MAX_ALLOWED_DEPTH).contains(&options.max_depth) {
        return Err(format!(
            "max_depth must be between 1 and {}",
            studio::MAX_ALLOWED_DEPTH
        ));
    }
    if options.services.is_empty() {
        options.services = studio::default_services_vec();
    }

    let info = studio::resolve_studio(caller, &options.studio_id)?;

    let raw_dir = if options.output_dir.trim().is_empty() {
        "roblox-place".to_string()
    } else {
        options.output_dir.clone()
    };
    let output_path = absolute_path(Path::new(&raw_dir))?;
    fs::create_dir_all(&output_path).map_err(|e| format!("create output directory: {e}"))?;

    let (files, skipped, chunks) =
        fetch_studio_scripts(caller, &info.id, &options.services, options.max_depth)?;

    let mut result = PullResult {
        studio_name: info.name.clone(),
        output_dir: output_path.display().to_string(),
        skipped,
        chunks,
        ..Default::default()
    };

    let mut tree = Map::new();
    tree.insert("$className".into(), Value::String("DataModel".into()));
    let mut rojo_tree = Map::new();
    rojo_tree.insert("$className".into(), Value::String("DataModel".into()));

    let mut seen_local: HashMap<PathBuf, String> = HashMap::new();
    let mut script_rel_paths: HashMap<String, String> = HashMap::new();

    for file in &files {
        let Ok((service, local_path)) = local_script_path(&output_path, file) else {
            result.skipped += 1;
            continue;
        };
        if let Some(prev) = seen_local.get(&local_path) {
            if prev != &file.display_path() {
                result.collisions += 1;
                continue;
            }
        }
        seen_local.insert(local_path.clone(), file.display_path());

        if let Some(parent) = local_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("create {} directory: {e}", file.display_path()))?;
        }
        fs::write(&local_path, file.source.as_bytes())
            .map_err(|e| format!("write {}: {e}", file.display_path()))?;

        if let Ok(rel) = local_path.strip_prefix(&output_path) {
            script_rel_paths.insert(file.key(), to_slash(rel));
        }

        if options.write_metadata {
            if let Some(meta) = file.to_meta() {
                let meta_path = meta_path_for_script(&local_path, file);
                if let Ok(mut bytes) = serde_json::to_vec_pretty(&meta) {
                    bytes.push(b'\n');
                    fs::write(&meta_path, bytes)
                        .map_err(|e| format!("write metadata {}: {e}", file.display_path()))?;
                    result.metadata_files += 1;
                }
            }
        }

        let service_rel = format!("src/{service}");
        tree.insert(service.clone(), json!({ "$path": service_rel }));
        rojo_tree.insert(
            service.clone(),
            json!({ "$className": service, "$path": format!("src/{service}") }),
        );
        result.scripts += 1;
    }

    write_project(&output_path, Value::Object(tree))?;
    if options.write_rojo_project {
        write_rojo_project(&output_path, Value::Object(rojo_tree))?;
        result.rojo_project = true;
    }
    if options.write_sourcemap {
        if let Ok(nodes) = write_sourcemap(
            caller,
            &info.id,
            &output_path,
            &options.services,
            options.max_depth,
            &files,
            &script_rel_paths,
        ) {
            result.sourcemap_nodes = nodes;
        }
    }

    Ok(result)
}

fn read_bulk_chunk(
    caller: &dyn ToolCaller,
    studio_id: &str,
    services: &[String],
    max_depth: usize,
    offset: usize,
) -> Result<BulkResponse, String> {
    let mut limit = BULK_CHUNK_SIZE;
    let mut last_err = String::new();
    while limit >= MIN_CHUNK_SIZE {
        let code = bulk_code(offset, limit, services, max_depth);
        match studio::execute_luau(caller, studio_id, "Edit", &code) {
            Ok(resp) => match parse_bulk_response(&resp) {
                Ok(chunk) => return Ok(chunk),
                Err(e) => last_err = e,
            },
            Err(e) => last_err = e,
        }
        limit /= 2;
    }
    Err(format!("bulk export chunk at offset {offset}: {last_err}"))
}

fn complete_sources(
    caller: &dyn ToolCaller,
    studio_id: &str,
    files: &mut HashMap<String, ScriptFile>,
) -> Result<(), String> {
    let keys: Vec<String> = files.keys().cloned().collect();
    for key in keys {
        let mut file = match files.get(&key) {
            Some(f) if !f.complete => f.clone(),
            _ => continue,
        };
        if file.source_length < file.source.len() {
            return Err(format!("source length mismatch for {}", file.display_path()));
        }
        while file.source.len() < file.source_length {
            let code = source_chunk_code(
                &file.path,
                &file.class_name,
                file.source.len(),
                SOURCE_CHUNK_SIZE,
            );
            let resp = studio::execute_luau(caller, studio_id, "Edit", &code)
                .map_err(|e| format!("read remaining source for {}: {e}", file.display_path()))?;
            let chunk = parse_bulk_response(&resp)?;
            if chunk.scripts.len() != 1 {
                return Err(format!("source chunk for {} was empty", file.display_path()));
            }
            let mut next = chunk.scripts.into_iter().next().unwrap();
            decode_source(&mut next)?;
            if next.source_offset != file.source.len() || next.source.is_empty() {
                return Err(format!(
                    "source chunk for {} was out of order",
                    file.display_path()
                ));
            }
            file.source.push_str(&next.source);
            file.complete = next.complete || file.source.len() >= file.source_length;
        }
        files.insert(key, file);
    }
    Ok(())
}

fn parse_bulk_response(resp: &ToolResult) -> Result<BulkResponse, String> {
    let text = studio::first_text(resp)?;
    studio::extract_json(&text)
}

fn decode_source(file: &mut ScriptFile) -> Result<(), String> {
    match file.encoding.as_str() {
        "" | "utf8" => Ok(()),
        "hex" => {
            let bytes = hex::decode(&file.source).map_err(|e| e.to_string())?;
            file.source = String::from_utf8_lossy(&bytes).into_owned();
            file.encoding.clear();
            Ok(())
        }
        other => Err(format!("unsupported source encoding {other:?}")),
    }
}

fn bulk_code(offset: usize, limit: usize, services: &[String], max_depth: usize) -> String {
    let services_json = serde_json::to_string(services).unwrap_or_else(|_| "[]".into());
    format!(
        r#"local HttpService = game:GetService("HttpService")
local CollectionService = game:GetService("CollectionService")
local requested = HttpService:JSONDecode({services_lit})
local offset = {offset}
local limit = {limit}
local maxDepth = {max_depth}
local maxPayloadSize = {MAX_PAYLOAD_SIZE}
local maxSourceSize = {SOURCE_CHUNK_SIZE}
local scripts = {{}}
local total = 0
local payloadSize = 0
local collecting = true

{path_helpers}

local function allowed(instance)
	if not requested then
		return true
	end
	local root, depth = rootService(instance)
	if depth > maxDepth then
		return false
	end
	for _, serviceName in ipairs(requested) do
		if root == serviceName then
			return true
		end
	end
	return false
end

local function safeAttributes(instance)
	local ok, attrs = pcall(function() return instance:GetAttributes() end)
	if not ok or not attrs then
		return nil
	end
	local out = {{}}
	local count = 0
	for k, v in pairs(attrs) do
		local t = typeof(v)
		if t == "string" or t == "number" or t == "boolean" then
			out[k] = v
			count += 1
		end
	end
	if count == 0 then
		return nil
	end
	return out
end

local function safeTags(instance)
	local ok, tags = pcall(function() return CollectionService:GetTags(instance) end)
	if not ok or not tags or #tags == 0 then
		return nil
	end
	return tags
end

{hex_encode}

for _, instance in ipairs(game:GetDescendants()) do
	if instance:IsA("LuaSourceContainer") and allowed(instance) then
		total += 1
		if total > offset and #scripts < limit and collecting then
			local path = pathOf(instance)
			local source = instance.Source
			local sourceChunk = source
			local complete = true
			if #source > maxSourceSize then
				sourceChunk = string.sub(source, 1, maxSourceSize)
				complete = false
			end
			local estimatedSize = (#sourceChunk * 3) + (#table.concat(path, ".") * 2) + 384
			if #scripts > 0 and payloadSize + estimatedSize > maxPayloadSize then
				collecting = false
			else
				local enabled = nil
				local runContext = nil
				if instance:IsA("BaseScript") then
					enabled = instance.Enabled
				end
				if instance:IsA("Script") then
					local okRC, rc = pcall(function() return instance.RunContext.Name end)
					if okRC and rc then
						runContext = rc
					end
				end
				table.insert(scripts, {{
					className = instance.ClassName,
					path = path,
					source = hexEncode(sourceChunk),
					hasChildren = #instance:GetChildren() > 0,
					sourceOffset = 0,
					sourceLength = #source,
					complete = complete,
					encoding = "hex",
					enabled = enabled,
					runContext = runContext,
					attributes = safeAttributes(instance),
					tags = safeTags(instance),
				}})
				payloadSize += estimatedSize
			end
		end
	end
end

return HttpService:JSONEncode({{
	total = total,
	offset = offset,
	scripts = scripts,
}})"#,
        services_lit = studio::luau_quote(&services_json),
        path_helpers = studio::LUAU_PATH_HELPERS,
        hex_encode = studio::LUAU_HEX_ENCODE,
    )
}

fn source_chunk_code(path: &[String], class_name: &str, offset: usize, limit: usize) -> String {
    let path_json = serde_json::to_string(path).unwrap_or_else(|_| "[]".into());
    let class_json = serde_json::to_string(class_name).unwrap_or_else(|_| "\"\"".into());
    format!(
        r#"local HttpService = game:GetService("HttpService")
local requestedPath = HttpService:JSONDecode({path_lit})
local requestedClass = HttpService:JSONDecode({class_lit})
local offset = {offset}
local limit = {limit}

{path_helpers}
{hex_encode}

for _, instance in ipairs(game:GetDescendants()) do
	if instance:IsA("LuaSourceContainer") and instance.ClassName == requestedClass and samePath(pathOf(instance), requestedPath) then
		local source = instance.Source
		local finish = math.min(#source, offset + limit)
		local chunk = string.sub(source, offset + 1, finish)
		return HttpService:JSONEncode({{
			total = 1,
			offset = 0,
			scripts = {{{{
				className = instance.ClassName,
				path = requestedPath,
				source = hexEncode(chunk),
				hasChildren = #instance:GetChildren() > 0,
				sourceOffset = offset,
				sourceLength = #source,
				complete = finish >= #source,
				encoding = "hex",
			}}}},
		}})
	end
end

return HttpService:JSONEncode({{
	total = 0,
	offset = 0,
	scripts = {{}},
}})"#,
        path_lit = studio::luau_quote(&path_json),
        class_lit = studio::luau_quote(&class_json),
        path_helpers = studio::LUAU_PATH_HELPERS,
        hex_encode = studio::LUAU_HEX_ENCODE,
    )
}

pub fn local_script_path(output_dir: &Path, file: &ScriptFile) -> Result<(String, PathBuf), String> {
    if file.path.len() < 2 {
        return Err(format!("invalid script path {:?}", file.display_path()));
    }
    let service = studio::sanitize_name(&file.path[0]);
    let name = studio::sanitize_name(file.path.last().unwrap());
    let mut base = output_dir.join("src").join(&service);
    for seg in &file.path[1..file.path.len() - 1] {
        base = base.join(studio::sanitize_name(seg));
    }
    let ext = studio::script_extension(&file.class_name);
    if file.has_children {
        Ok((service, base.join(name).join(format!("init{ext}"))))
    } else {
        Ok((service, base.join(format!("{name}{ext}"))))
    }
}

pub fn meta_path_for_script(local_path: &Path, file: &ScriptFile) -> PathBuf {
    if file.has_children {
        local_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("init.meta.json")
    } else {
        let ext = studio::script_extension(&file.class_name);
        let s = local_path.to_string_lossy();
        let trimmed = s.strip_suffix(ext).unwrap_or(&s);
        PathBuf::from(format!("{trimmed}.meta.json"))
    }
}

fn write_project(output_dir: &Path, tree: Value) -> Result<(), String> {
    let name = output_dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "roblox-place".into());
    let payload = json!({
        "name": name,
        "format": "gojo-v1",
        "tree": tree,
    });
    let mut bytes = serde_json::to_vec_pretty(&payload).map_err(|e| e.to_string())?;
    bytes.push(b'\n');
    fs::write(output_dir.join("place.json"), bytes).map_err(|e| format!("write place.json: {e}"))
}

fn write_rojo_project(output_dir: &Path, tree: Value) -> Result<(), String> {
    let name = output_dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "roblox-place".into());
    let payload = json!({
        "name": name,
        "tree": tree,
    });
    let mut bytes = serde_json::to_vec_pretty(&payload).map_err(|e| e.to_string())?;
    bytes.push(b'\n');
    fs::write(output_dir.join("default.project.json"), bytes)
        .map_err(|e| format!("write default.project.json: {e}"))
}

fn write_sourcemap(
    caller: &dyn ToolCaller,
    studio_id: &str,
    output_dir: &Path,
    services: &[String],
    max_depth: usize,
    scripts: &[ScriptFile],
    script_rel_paths: &HashMap<String, String>,
) -> Result<usize, String> {
    let name = output_dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "roblox-place".into());

    let mut root = SourcemapNode {
        name,
        class_name: "DataModel".into(),
        file_paths: Vec::new(),
        children: Vec::new(),
    };

    if let Ok(remote_children) = fetch_studio_hierarchy(caller, studio_id, services, max_depth) {
        if !remote_children.is_empty() {
            root.children = remote_children;
        }
    }

    for script in scripts {
        if script.path.len() < 2 {
            continue;
        }
        let rel = script_rel_paths.get(&script.key()).cloned().unwrap_or_default();
        ensure_script_node(&mut root, &script.path, &script.class_name, &rel);
    }

    sort_sourcemap(&mut root);
    let count = count_sourcemap_nodes(&root);

    let mut bytes = serde_json::to_vec_pretty(&root).map_err(|e| e.to_string())?;
    bytes.push(b'\n');
    fs::write(output_dir.join("sourcemap.json"), bytes)
        .map_err(|e| format!("write sourcemap.json: {e}"))?;
    Ok(count)
}

fn fetch_studio_hierarchy(
    caller: &dyn ToolCaller,
    studio_id: &str,
    services: &[String],
    max_depth: usize,
) -> Result<Vec<SourcemapNode>, String> {
    let services_json = serde_json::to_string(services).unwrap_or_else(|_| "[]".into());
    let code = format!(
        r#"local HttpService = game:GetService("HttpService")
local requested = HttpService:JSONDecode({services_lit})
local maxDepth = {max_depth}
local maxNodes = 8000
local nodeCount = 0

local keepClasses = {{
	Folder = true, Configuration = true, RemoteEvent = true, RemoteFunction = true,
	UnreliableRemoteEvent = true, BindableEvent = true, BindableFunction = true,
	ModuleScript = true, Script = true, LocalScript = true,
	StarterPlayerScripts = true, StarterCharacterScripts = true,
	ScreenGui = true, BillboardGui = true, SurfaceGui = true,
	Model = true, Tool = true, Actor = true, Team = true, SoundGroup = true,
}}

local function shouldInclude(inst)
	return inst:IsA("LuaSourceContainer") or inst:IsA("ValueBase") or keepClasses[inst.ClassName] == true
end

local function walk(inst, depth)
	if depth > maxDepth or nodeCount >= maxNodes then return nil end
	local childrenOut = {{}}
	for _, child in ipairs(inst:GetChildren()) do
		if nodeCount >= maxNodes then break end
		local childNode = walk(child, depth + 1)
		if childNode then table.insert(childrenOut, childNode) end
	end
	if depth == 0 or shouldInclude(inst) or #childrenOut > 0 then
		nodeCount += 1
		local node = {{ name = inst.Name, className = inst.ClassName }}
		if #childrenOut > 0 then node.children = childrenOut end
		return node
	end
	return nil
end

local servicesOut = {{}}
for _, serviceName in ipairs(requested) do
	local ok, svc = pcall(function() return game:GetService(serviceName) end)
	if not ok or not svc then svc = game:FindFirstChild(serviceName) end
	if svc then
		local node = walk(svc, 0)
		if node then table.insert(servicesOut, node) end
	end
end

return HttpService:JSONEncode({{ services = servicesOut }})"#,
        services_lit = studio::luau_quote(&services_json),
    );

    let resp = studio::execute_luau(caller, studio_id, "Edit", &code)?;
    let text = studio::first_text(&resp)?;
    #[derive(Deserialize)]
    struct Payload {
        #[serde(default)]
        services: Vec<SourcemapNode>,
    }
    let payload: Payload = studio::extract_json(&text)?;
    Ok(payload.services)
}

fn ensure_script_node(root: &mut SourcemapNode, path: &[String], class_name: &str, rel_path: &str) {
    let mut curr = root;
    for (i, seg) in path.iter().enumerate() {
        let is_leaf = i + 1 == path.len();
        let pos = curr
            .children
            .iter()
            .position(|c| c.name == *seg && (!is_leaf || c.class_name == class_name));
        let idx = match pos {
            Some(idx) => idx,
            None => {
                let cls = if i == 0 {
                    seg.clone()
                } else if is_leaf {
                    class_name.to_string()
                } else {
                    "Folder".to_string()
                };
                curr.children.push(SourcemapNode {
                    name: seg.clone(),
                    class_name: cls,
                    file_paths: Vec::new(),
                    children: Vec::new(),
                });
                curr.children.len() - 1
            }
        };
        curr = &mut curr.children[idx];
        if is_leaf && !rel_path.is_empty()
            && !curr
                .file_paths
                .iter()
                .any(|p| p.eq_ignore_ascii_case(rel_path))
        {
            curr.file_paths.push(rel_path.to_string());
        }
    }
}

fn sort_sourcemap(node: &mut SourcemapNode) {
    node.children.sort_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then_with(|| a.class_name.cmp(&b.class_name))
    });
    for child in &mut node.children {
        sort_sourcemap(child);
    }
}

fn count_sourcemap_nodes(node: &SourcemapNode) -> usize {
    1 + node
        .children
        .iter()
        .map(count_sourcemap_nodes)
        .sum::<usize>()
}

pub fn absolute_path(p: &Path) -> Result<PathBuf, String> {
    if p.is_absolute() {
        Ok(p.to_path_buf())
    } else {
        Ok(std::env::current_dir()
            .map_err(|e| format!("current_dir: {e}"))?
            .join(p))
    }
}

pub fn to_slash(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

pub fn format_result(result: &PullResult) -> String {
    let mut msg = format!(
        "Pulled {} scripts from {} into {} in {} bulk chunks",
        result.scripts, result.studio_name, result.output_dir, result.chunks
    );
    let mut extras = Vec::new();
    if result.metadata_files > 0 {
        extras.push(format!("{} meta files", result.metadata_files));
    }
    if result.rojo_project {
        extras.push("default.project.json".into());
    }
    if result.sourcemap_nodes > 0 {
        extras.push(format!("sourcemap.json ({} nodes)", result.sourcemap_nodes));
    }
    if !extras.is_empty() {
        msg.push_str(&format!(" [{}]", extras.join(", ")));
    }
    if result.skipped > 0 || result.failed > 0 || result.collisions > 0 {
        msg.push_str(&format!(
            " ({} skipped, {} failed, {} collisions)",
            result.skipped, result.failed, result.collisions
        ));
    }
    msg
}
