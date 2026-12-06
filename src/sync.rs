use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crate::protocol::{text_result, ToolCaller, ToolDefinition, ToolHandler, ToolResult};
use crate::pull::{self, PullOptions, ScriptFile, ScriptMeta};
use crate::studio;

pub const DIFF_TOOL_NAME: &str = "diff_roblox_scripts";
pub const PUSH_TOOL_NAME: &str = "push_roblox_scripts";

const PUSH_MAX_PAYLOAD_BYTES: usize = 70_000;
const PUSH_SOURCE_CHUNK_SIZE: usize = 32_000;

#[derive(Debug, Clone)]
pub struct LocalScript {
    pub path: Vec<String>,
    pub class_name: String,
    #[allow(dead_code)]
    pub local_path: PathBuf,
    pub rel_path: String,
    pub source: String,
    pub meta: Option<ScriptMeta>,
    pub hash: String,
}

impl LocalScript {
    pub fn display_path(&self) -> String {
        self.path.join(".")
    }

    pub fn key(&self) -> String {
        format!("{}\0{}", self.path.join("\0"), self.class_name)
    }
}

pub fn normalize_source(s: &str) -> String {
    s.replace("\r\n", "\n")
}

pub fn hash_script(source: &str, meta: Option<&ScriptMeta>) -> String {
    let mut hasher = Sha256::new();
    hasher.update(normalize_source(source).as_bytes());
    if let Some(m) = meta {
        if let Ok(bytes) = serde_json::to_vec(m) {
            hasher.update([0u8]);
            hasher.update(&bytes);
        }
    }
    hex::encode(hasher.finalize())
}

pub fn scan_local(
    project_dir: &str,
    services: &[String],
    paths_filter: &[String],
) -> Result<Vec<LocalScript>, String> {
    let abs_root = pull::absolute_path(Path::new(project_dir))?;
    let src_dir = abs_root.join("src");
    if !src_dir.is_dir() {
        return Err(format!("source directory {} not found", src_dir.display()));
    }

    let service_set: HashSet<String> = services
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();

    let mut scripts = Vec::new();
    walk_src_dir(&src_dir, &src_dir, &service_set, paths_filter, &mut scripts)?;

    scripts.sort_by(|a, b| {
        a.display_path()
            .cmp(&b.display_path())
            .then_with(|| a.class_name.cmp(&b.class_name))
    });
    Ok(scripts)
}

fn walk_src_dir(
    src_root: &Path,
    dir: &Path,
    service_set: &HashSet<String>,
    paths_filter: &[String],
    out: &mut Vec<LocalScript>,
) -> Result<(), String> {
    let entries = fs::read_dir(dir).map_err(|e| format!("read {}: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        let file_name = entry.file_name().to_string_lossy().into_owned();
        if path.is_dir() {
            if file_name.starts_with('.') {
                continue;
            }
            walk_src_dir(src_root, &path, service_set, paths_filter, out)?;
            continue;
        }

        let Some((class_name, base_name, is_init)) = parse_script_file_name(&file_name) else {
            continue;
        };
        let Ok(rel_from_src) = path.strip_prefix(src_root) else {
            continue;
        };
        let rel_slash = pull::to_slash(rel_from_src);
        let parent_rel = rel_from_src
            .parent()
            .map(pull::to_slash)
            .unwrap_or_default();
        if parent_rel.is_empty() || parent_rel == "." {
            continue;
        }
        let dir_parts: Vec<String> = parent_rel.split('/').map(|s| s.to_string()).collect();

        let mut instance_path = Vec::new();
        if is_init {
            if dir_parts.len() < 2 {
                continue;
            }
            instance_path.extend(dir_parts);
        } else {
            instance_path.extend(dir_parts);
            instance_path.push(base_name.clone());
        }

        if !service_set.is_empty() && !service_set.contains(&instance_path[0].to_ascii_lowercase()) {
            continue;
        }

        let rel_from_root = format!("src/{rel_slash}");
        if !paths_filter.is_empty() && !matches_path_filter(&instance_path, &rel_from_root, paths_filter) {
            continue;
        }

        let raw = fs::read_to_string(&path)
            .map_err(|e| format!("read {rel_from_root}: {e}"))?;
        let source = normalize_source(&raw);
        let meta = read_companion_meta(&path, is_init, &base_name);
        let hash = hash_script(&source, meta.as_ref());

        out.push(LocalScript {
            path: instance_path,
            class_name: class_name.to_string(),
            local_path: path,
            rel_path: rel_from_root,
            source,
            meta,
            hash,
        });
    }
    Ok(())
}

fn parse_script_file_name(name: &str) -> Option<(&'static str, String, bool)> {
    let lower = name.to_ascii_lowercase();
    let suffixes = [
        (".server.luau", "Script"),
        (".client.luau", "LocalScript"),
        (".server.lua", "Script"),
        (".client.lua", "LocalScript"),
        (".luau", "ModuleScript"),
        (".lua", "ModuleScript"),
    ];
    for (ext, class) in suffixes {
        if lower.ends_with(ext) {
            let stem = &name[..name.len() - ext.len()];
            if stem.is_empty() {
                return None;
            }
            return Some((class, stem.to_string(), stem.eq_ignore_ascii_case("init")));
        }
    }
    None
}

fn read_companion_meta(script_path: &Path, is_init: bool, base_name: &str) -> Option<ScriptMeta> {
    let parent = script_path.parent()?;
    let meta_path = if is_init {
        parent.join("init.meta.json")
    } else {
        parent.join(format!("{base_name}.meta.json"))
    };
    let raw = fs::read_to_string(meta_path).ok()?;
    let meta: ScriptMeta = serde_json::from_str(&raw).ok()?;
    if meta.properties.is_none() && meta.attributes.is_none() && meta.tags.is_none() {
        None
    } else {
        Some(meta)
    }
}

fn matches_path_filter(instance_path: &[String], rel_path: &str, filters: &[String]) -> bool {
    let dotted = instance_path.join(".").to_ascii_lowercase();
    let rel_lower = rel_path.replace('\\', "/").to_ascii_lowercase();
    for raw in filters {
        let f = raw.trim().replace('\\', "/").to_ascii_lowercase();
        if f.is_empty() {
            continue;
        }
        if f == dotted || dotted.starts_with(&format!("{f}.")) {
            return true;
        }
        let f_trim = f.trim_end_matches('/');
        if f == rel_lower
            || rel_lower.starts_with(&format!("{f_trim}/"))
            || rel_lower.ends_with(&format!("/{f}"))
        {
            return true;
        }
    }
    false
}

#[derive(Debug, Clone)]
pub struct DiffOptions {
    pub studio_id: String,
    pub project_dir: String,
    pub services: Vec<String>,
    pub paths: Vec<String>,
    pub max_depth: usize,
    pub include_patch: bool,
}

impl Default for DiffOptions {
    fn default() -> Self {
        Self {
            studio_id: String::new(),
            project_dir: "roblox-place".into(),
            services: Vec::new(),
            paths: Vec::new(),
            max_depth: studio::DEFAULT_MAX_DEPTH,
            include_patch: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiffEntry {
    pub path: Vec<String>,
    #[serde(rename = "className")]
    pub class_name: String,
    #[serde(rename = "relPath", default)]
    pub rel_path: String,
    pub status: String,
    #[serde(rename = "localLines", default)]
    pub local_lines: usize,
    #[serde(rename = "studioLines", default)]
    pub studio_lines: usize,
    #[serde(rename = "metaChanged", default)]
    pub meta_changed: bool,
    #[serde(default)]
    pub patch: String,
}

impl DiffEntry {
    pub fn display_path(&self) -> String {
        self.path.join(".")
    }

    pub fn key(&self) -> String {
        format!("{}\0{}", self.path.join("\0"), self.class_name)
    }
}

#[derive(Debug, Clone)]
pub struct DiffResult {
    pub studio_id: String,
    pub studio_name: String,
    pub project_dir: String,
    pub added: Vec<DiffEntry>,
    pub modified: Vec<DiffEntry>,
    pub deleted: Vec<DiffEntry>,
    pub unchanged: usize,
    local_by_key: HashMap<String, LocalScript>,
    studio_by_key: HashMap<String, ScriptFile>,
}

#[derive(Debug, Clone)]
pub struct PushOptions {
    pub studio_id: String,
    pub project_dir: String,
    pub services: Vec<String>,
    pub paths: Vec<String>,
    pub max_depth: usize,
    pub dry_run: bool,
    pub delete: bool,
    pub force: bool,
}

impl Default for PushOptions {
    fn default() -> Self {
        Self {
            studio_id: String::new(),
            project_dir: "roblox-place".into(),
            services: Vec::new(),
            paths: Vec::new(),
            max_depth: studio::DEFAULT_MAX_DEPTH,
            dry_run: false,
            delete: false,
            force: false,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct PushResult {
    pub studio_name: String,
    pub project_dir: String,
    pub dry_run: bool,
    pub created: usize,
    pub updated: usize,
    pub deleted: usize,
    pub unchanged: usize,
    pub batches: usize,
    pub paths: Vec<String>,
}

pub fn diff(caller: &dyn ToolCaller, opts: DiffOptions) -> Result<DiffResult, String> {
    let dir = if opts.project_dir.trim().is_empty() {
        "roblox-place".to_string()
    } else {
        opts.project_dir.clone()
    };
    let abs_dir = pull::absolute_path(Path::new(&dir))?;
    let abs_str = abs_dir.display().to_string();
    let max_depth = if opts.max_depth == 0 {
        studio::DEFAULT_MAX_DEPTH
    } else {
        opts.max_depth
    };

    let local_scripts = scan_local(&abs_str, &opts.services, &opts.paths)?;
    let services: Vec<String> = if !opts.services.is_empty() {
        opts.services.clone()
    } else {
        let mut set: HashSet<String> = HashSet::new();
        for ls in &local_scripts {
            if let Some(svc) = ls.path.first() {
                set.insert(svc.clone());
            }
        }
        if !set.is_empty() {
            let mut v: Vec<String> = set.into_iter().collect();
            v.sort();
            v
        } else {
            studio::default_services_vec()
        }
    };

    let info = studio::resolve_studio(caller, &opts.studio_id)?;
    let (remote_scripts, _, _) = pull::fetch_studio_scripts(caller, &info.id, &services, max_depth)?;

    let mut local_by_key = HashMap::with_capacity(local_scripts.len());
    for ls in local_scripts {
        local_by_key.insert(ls.key(), ls);
    }

    let mut studio_by_key = HashMap::with_capacity(remote_scripts.len());
    for rs in remote_scripts {
        if !opts.paths.is_empty() && !matches_path_filter(&rs.path, "", &opts.paths) {
            continue;
        }
        studio_by_key.insert(rs.key(), rs);
    }

    let mut added = Vec::new();
    let mut modified = Vec::new();
    let mut deleted = Vec::new();
    let mut unchanged = 0usize;

    for (key, ls) in &local_by_key {
        match studio_by_key.get(key) {
            None => added.push(DiffEntry {
                path: ls.path.clone(),
                class_name: ls.class_name.clone(),
                rel_path: ls.rel_path.clone(),
                status: "added_local".into(),
                local_lines: count_lines(&ls.source),
                studio_lines: 0,
                meta_changed: false,
                patch: String::new(),
            }),
            Some(rs) => {
                let remote_source = normalize_source(&rs.source);
                let source_differs = ls.source != remote_source;
                let meta_differs = meta_changed(ls.meta.as_ref(), rs);
                if !source_differs && !meta_differs {
                    unchanged += 1;
                    continue;
                }
                let patch = if opts.include_patch && source_differs {
                    build_snippet_diff(&remote_source, &ls.source, 40)
                } else {
                    String::new()
                };
                modified.push(DiffEntry {
                    path: ls.path.clone(),
                    class_name: ls.class_name.clone(),
                    rel_path: ls.rel_path.clone(),
                    status: "modified".into(),
                    local_lines: count_lines(&ls.source),
                    studio_lines: count_lines(&remote_source),
                    meta_changed: meta_differs,
                    patch,
                });
            }
        }
    }

    for (key, rs) in &studio_by_key {
        if !local_by_key.contains_key(key) {
            deleted.push(DiffEntry {
                path: rs.path.clone(),
                class_name: rs.class_name.clone(),
                rel_path: String::new(),
                status: "deleted_local".into(),
                local_lines: 0,
                studio_lines: count_lines(&normalize_source(&rs.source)),
                meta_changed: false,
                patch: String::new(),
            });
        }
    }

    sort_diff_entries(&mut added);
    sort_diff_entries(&mut modified);
    sort_diff_entries(&mut deleted);

    Ok(DiffResult {
        studio_id: info.id,
        studio_name: info.name,
        project_dir: abs_str,
        added,
        modified,
        deleted,
        unchanged,
        local_by_key,
        studio_by_key,
    })
}

pub fn push(caller: &dyn ToolCaller, opts: PushOptions) -> Result<PushResult, String> {
    let diff_res = diff(
        caller,
        DiffOptions {
            studio_id: opts.studio_id.clone(),
            project_dir: opts.project_dir.clone(),
            services: opts.services.clone(),
            paths: opts.paths.clone(),
            max_depth: opts.max_depth,
            include_patch: false,
        },
    )?;

    let mut to_upsert: Vec<LocalScript> = Vec::new();
    let mut created_count = 0usize;
    let mut updated_count = 0usize;
    let mut touched_paths = Vec::new();
    let mut seen_keys = HashSet::new();

    for e in &diff_res.added {
        if let Some(ls) = diff_res.local_by_key.get(&e.key()) {
            seen_keys.insert(ls.key());
            to_upsert.push(ls.clone());
            created_count += 1;
            touched_paths.push(format!("+{} ({})", e.display_path(), e.class_name));
        }
    }
    for e in &diff_res.modified {
        if let Some(ls) = diff_res.local_by_key.get(&e.key()) {
            seen_keys.insert(ls.key());
            to_upsert.push(ls.clone());
            updated_count += 1;
            touched_paths.push(format!("~{} ({})", e.display_path(), e.class_name));
        }
    }
    if opts.force {
        for (key, ls) in &diff_res.local_by_key {
            if diff_res.studio_by_key.contains_key(key) && seen_keys.insert(key.clone()) {
                to_upsert.push(ls.clone());
                updated_count += 1;
                touched_paths.push(format!("~{} ({})", ls.display_path(), ls.class_name));
            }
        }
    }

    let mut to_delete = Vec::new();
    if opts.delete {
        for e in &diff_res.deleted {
            to_delete.push(e.clone());
            touched_paths.push(format!("-{} ({})", e.display_path(), e.class_name));
        }
    }

    let mut result = PushResult {
        studio_name: diff_res.studio_name.clone(),
        project_dir: diff_res.project_dir.clone(),
        dry_run: opts.dry_run,
        created: created_count,
        updated: updated_count,
        deleted: to_delete.len(),
        unchanged: if opts.force { 0 } else { diff_res.unchanged },
        batches: 0,
        paths: touched_paths,
    };

    if opts.dry_run || (to_upsert.is_empty() && to_delete.is_empty()) {
        return Ok(result);
    }

    result.batches += apply_upserts(caller, &diff_res.studio_id, &to_upsert)?;
    if !to_delete.is_empty() {
        apply_deletes(caller, &diff_res.studio_id, &to_delete)?;
        result.batches += 1;
    }
    Ok(result)
}

#[derive(Serialize)]
struct UpsertItem {
    path: Vec<String>,
    #[serde(rename = "className")]
    class_name: String,
    #[serde(rename = "sourceHex")]
    source_hex: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    meta: Option<ScriptMeta>,
}

pub fn apply_upserts(
    caller: &dyn ToolCaller,
    studio_id: &str,
    scripts: &[LocalScript],
) -> Result<usize, String> {
    let mut batches = 0usize;
    let mut small_batch: Vec<UpsertItem> = Vec::new();
    let mut batch_size = 0usize;

    let flush = |small: &mut Vec<UpsertItem>, bsize: &mut usize, count: &mut usize| -> Result<(), String> {
        if small.is_empty() {
            return Ok(());
        }
        execute_upsert_batch(caller, studio_id, small)?;
        *count += 1;
        small.clear();
        *bsize = 0;
        Ok(())
    };

    for sc in scripts {
        if sc.source.len() > PUSH_SOURCE_CHUNK_SIZE {
            flush(&mut small_batch, &mut batch_size, &mut batches)?;
            batches += execute_chunked_upsert(caller, studio_id, sc)?;
            continue;
        }
        let encoded = hex::encode(sc.source.as_bytes());
        let estimated = encoded.len() + 512;
        if !small_batch.is_empty() && batch_size + estimated > PUSH_MAX_PAYLOAD_BYTES {
            flush(&mut small_batch, &mut batch_size, &mut batches)?;
        }
        small_batch.push(UpsertItem {
            path: sc.path.clone(),
            class_name: sc.class_name.clone(),
            source_hex: encoded,
            meta: sc.meta.clone(),
        });
        batch_size += estimated;
    }
    flush(&mut small_batch, &mut batch_size, &mut batches)?;
    Ok(batches)
}

fn execute_upsert_batch(
    caller: &dyn ToolCaller,
    studio_id: &str,
    items: &[UpsertItem],
) -> Result<(), String> {
    let payload = serde_json::to_string(items).map_err(|e| format!("encode push batch: {e}"))?;
    let code = format!(
        r#"local HttpService = game:GetService("HttpService")
local CollectionService = game:GetService("CollectionService")
local ChangeHistoryService = game:GetService("ChangeHistoryService")
local items = HttpService:JSONDecode({payload_lit})

{hex_decode}

local function findOrCreateService(name)
	local ok, svc = pcall(function() return game:GetService(name) end)
	if ok and svc then return svc end
	return game:FindFirstChild(name)
end

local function findChildOfClass(parent, name, className)
	for _, child in ipairs(parent:GetChildren()) do
		if child.Name == name and child.ClassName == className then return child end
	end
	return nil
end

local function applyMeta(inst, meta)
	if not meta then return end
	if meta.properties then
		if meta.properties.Enabled ~= nil and inst:IsA("BaseScript") then
			pcall(function() inst.Enabled = meta.properties.Enabled end)
		end
		if meta.properties.RunContext and inst:IsA("Script") then
			pcall(function()
				local rc = Enum.RunContext[meta.properties.RunContext]
				if rc then inst.RunContext = rc end
			end)
		end
	end
	if meta.attributes then
		for k, v in pairs(meta.attributes) do
			pcall(function() inst:SetAttribute(k, v) end)
		end
	end
	if meta.tags then
		for _, tag in ipairs(meta.tags) do
			pcall(function() CollectionService:AddTag(inst, tag) end)
		end
	end
end

local okRec, recording = pcall(function()
	return ChangeHistoryService:TryBeginRecording("GojoPush", "Gojo Push Scripts")
end)

local applied = 0
local errorsList = {{}}
for _, item in ipairs(items) do
	local okItem, errItem = pcall(function()
		local path = item.path
		local parent = findOrCreateService(path[1])
		if not parent then error("service not found: " .. tostring(path[1])) end
		for i = 2, #path - 1 do
			local seg = path[i]
			local nextInst = parent:FindFirstChild(seg)
			if not nextInst then
				nextInst = Instance.new("Folder")
				nextInst.Name = seg
				nextInst.Parent = parent
			end
			parent = nextInst
		end
		local leafName = path[#path]
		local target = findChildOfClass(parent, leafName, item.className)
		if not target then
			target = Instance.new(item.className)
			target.Name = leafName
			target.Parent = parent
		end
		target.Source = hexDecode(item.sourceHex)
		applyMeta(target, item.meta)
		applied += 1
	end)
	if not okItem then table.insert(errorsList, tostring(errItem)) end
end

if okRec and recording then
	pcall(function()
		ChangeHistoryService:FinishRecording(recording, Enum.FinishRecordingOperation.Commit)
	end)
end

return HttpService:JSONEncode({{ applied = applied, errors = errorsList }})"#,
        payload_lit = studio::luau_quote(&payload),
        hex_decode = studio::LUAU_HEX_DECODE,
    );

    let resp = studio::execute_luau(caller, studio_id, "Edit", &code)
        .map_err(|e| format!("push scripts batch: {e}"))?;
    let text = studio::first_text(&resp)?;
    #[derive(Deserialize)]
    struct BatchResp {
        #[serde(default)]
        errors: Vec<String>,
    }
    let parsed: BatchResp = studio::extract_json(&text)?;
    if !parsed.errors.is_empty() {
        return Err(format!("Studio push errors: {}", parsed.errors.join("; ")));
    }
    Ok(())
}

fn execute_chunked_upsert(
    caller: &dyn ToolCaller,
    studio_id: &str,
    sc: &LocalScript,
) -> Result<usize, String> {
    let bytes = sc.source.as_bytes();
    let mut total_chunks = 0usize;
    let path_json = serde_json::to_string(&sc.path).unwrap_or_else(|_| "[]".into());
    let meta_json = sc
        .meta
        .as_ref()
        .and_then(|m| serde_json::to_string(m).ok())
        .unwrap_or_else(|| "null".into());

    let mut offset = 0usize;
    while offset < bytes.len() {
        let end = (offset + PUSH_SOURCE_CHUNK_SIZE).min(bytes.len());
        let chunk_hex = hex::encode(&bytes[offset..end]);
        let is_first = offset == 0;
        let is_last = end >= bytes.len();

        let code = format!(
            r#"local HttpService = game:GetService("HttpService")
local CollectionService = game:GetService("CollectionService")
local ChangeHistoryService = game:GetService("ChangeHistoryService")
local path = HttpService:JSONDecode({path_lit})
local className = {class_lit}
local chunkHex = {chunk_lit}
local isFirst = {is_first}
local isLast = {is_last}
local meta = HttpService:JSONDecode({meta_lit})

{hex_decode}

if isFirst then _G.__gojo_upload_buf = {{}} end
table.insert(_G.__gojo_upload_buf, hexDecode(chunkHex))
if not isLast then
	return HttpService:JSONEncode({{ applied = 0, buffered = #_G.__gojo_upload_buf }})
end

local fullSource = table.concat(_G.__gojo_upload_buf)
_G.__gojo_upload_buf = nil

local okRec, recording = pcall(function()
	return ChangeHistoryService:TryBeginRecording("GojoPush", "Gojo Push Script")
end)

local okSvc, parent = pcall(function() return game:GetService(path[1]) end)
if not okSvc or not parent then parent = game:FindFirstChild(path[1]) end
if not parent then error("service not found: " .. tostring(path[1])) end
for i = 2, #path - 1 do
	local nextInst = parent:FindFirstChild(path[i])
	if not nextInst then
		nextInst = Instance.new("Folder")
		nextInst.Name = path[i]
		nextInst.Parent = parent
	end
	parent = nextInst
end
local target = nil
for _, child in ipairs(parent:GetChildren()) do
	if child.Name == path[#path] and child.ClassName == className then
		target = child
		break
	end
end
if not target then
	target = Instance.new(className)
	target.Name = path[#path]
	target.Parent = parent
end
target.Source = fullSource

if meta then
	if meta.properties then
		if meta.properties.Enabled ~= nil and target:IsA("BaseScript") then
			pcall(function() target.Enabled = meta.properties.Enabled end)
		end
		if meta.properties.RunContext and target:IsA("Script") then
			pcall(function()
				local rc = Enum.RunContext[meta.properties.RunContext]
				if rc then target.RunContext = rc end
			end)
		end
	end
	if meta.attributes then
		for k, v in pairs(meta.attributes) do pcall(function() target:SetAttribute(k, v) end) end
	end
	if meta.tags then
		for _, tag in ipairs(meta.tags) do pcall(function() CollectionService:AddTag(target, tag) end) end
	end
end

if okRec and recording then
	pcall(function() ChangeHistoryService:FinishRecording(recording, Enum.FinishRecordingOperation.Commit) end)
end
return HttpService:JSONEncode({{ applied = 1 }})"#,
            path_lit = studio::luau_quote(&path_json),
            class_lit = studio::luau_quote(&sc.class_name),
            chunk_lit = studio::luau_quote(&chunk_hex),
            meta_lit = studio::luau_quote(&meta_json),
            hex_decode = studio::LUAU_HEX_DECODE,
        );

        studio::execute_luau(caller, studio_id, "Edit", &code)
            .map_err(|e| format!("push chunk for {}: {e}", sc.display_path()))?;
        total_chunks += 1;
        offset = end;
    }
    Ok(total_chunks)
}

pub fn apply_deletes(
    caller: &dyn ToolCaller,
    studio_id: &str,
    entries: &[DiffEntry],
) -> Result<(), String> {
    #[derive(Serialize)]
    struct DelItem<'a> {
        path: &'a [String],
        #[serde(rename = "className")]
        class_name: &'a str,
    }
    let items: Vec<DelItem<'_>> = entries
        .iter()
        .map(|e| DelItem {
            path: &e.path,
            class_name: &e.class_name,
        })
        .collect();
    let payload = serde_json::to_string(&items).map_err(|e| e.to_string())?;
    let code = format!(
        r#"local HttpService = game:GetService("HttpService")
local ChangeHistoryService = game:GetService("ChangeHistoryService")
local items = HttpService:JSONDecode({payload_lit})

{path_helpers}

local okRec, recording = pcall(function()
	return ChangeHistoryService:TryBeginRecording("GojoDelete", "Gojo Delete Scripts")
end)

local deleted = 0
for _, item in ipairs(items) do
	for _, inst in ipairs(game:GetDescendants()) do
		if inst:IsA("LuaSourceContainer") and inst.ClassName == item.className and samePath(pathOf(inst), item.path) then
			inst:Destroy()
			deleted += 1
			break
		end
	end
end

if okRec and recording then
	pcall(function() ChangeHistoryService:FinishRecording(recording, Enum.FinishRecordingOperation.Commit) end)
end

return HttpService:JSONEncode({{ deleted = deleted }})"#,
        payload_lit = studio::luau_quote(&payload),
        path_helpers = studio::LUAU_PATH_HELPERS,
    );
    studio::execute_luau(caller, studio_id, "Edit", &code)?;
    Ok(())
}

#[derive(Debug, Clone)]
pub struct WatchSyncOptions {
    pub studio_id: String,
    pub project_dir: String,
    pub services: Vec<String>,
    pub max_depth: usize,
    pub delete: bool,
    pub pull_first: bool,
    pub poll_interval: Duration,
}

pub fn watch_sync(
    stop_flag: &AtomicBool,
    caller: &dyn ToolCaller,
    opts: WatchSyncOptions,
    mut on_event: impl FnMut(String),
) -> Result<(), String> {
    let dir = if opts.project_dir.trim().is_empty() {
        "roblox-place".to_string()
    } else {
        opts.project_dir.clone()
    };
    let abs_dir = pull::absolute_path(Path::new(&dir))?;
    let abs_str = abs_dir.display().to_string();
    let poll = if opts.poll_interval.is_zero() {
        Duration::from_millis(400)
    } else {
        opts.poll_interval
    };
    let max_depth = if opts.max_depth == 0 {
        studio::DEFAULT_MAX_DEPTH
    } else {
        opts.max_depth
    };

    let info = studio::resolve_studio(caller, &opts.studio_id)?;

    if opts.pull_first {
        on_event(format!("Initial pull from Studio {:?} into {}...", info.name, abs_str));
        let res = pull::pull(
            caller,
            PullOptions {
                studio_id: info.id.clone(),
                output_dir: abs_str.clone(),
                services: opts.services.clone(),
                max_depth,
                ..Default::default()
            },
        )?;
        on_event(pull::format_result(&res));
    }

    let initial = scan_local(&abs_str, &opts.services, &[])?;
    let mut prev: HashMap<String, LocalScript> = initial
        .into_iter()
        .map(|sc| (sc.key(), sc))
        .collect();

    on_event(format!(
        "Watching {} ({} scripts) -> Studio {:?}",
        abs_dir.join("src").display(),
        prev.len(),
        info.name
    ));

    while !stop_flag.load(Ordering::Relaxed) {
        thread::sleep(poll);
        if stop_flag.load(Ordering::Relaxed) {
            break;
        }
        let Ok(current) = scan_local(&abs_str, &opts.services, &[]) else {
            continue;
        };
        let mut curr_map = HashMap::with_capacity(current.len());
        let mut changed = Vec::new();
        for sc in current {
            let key = sc.key();
            if prev.get(&key).map(|old| old.hash != sc.hash).unwrap_or(true) {
                changed.push(sc.clone());
            }
            curr_map.insert(key, sc);
        }

        let mut removed = Vec::new();
        if opts.delete {
            for (key, old) in &prev {
                if !curr_map.contains_key(key) {
                    removed.push(DiffEntry {
                        path: old.path.clone(),
                        class_name: old.class_name.clone(),
                        rel_path: old.rel_path.clone(),
                        status: "deleted_local".into(),
                        local_lines: 0,
                        studio_lines: 0,
                        meta_changed: false,
                        patch: String::new(),
                    });
                }
            }
        }

        if changed.is_empty() && removed.is_empty() {
            continue;
        }

        if !changed.is_empty() {
            if let Err(err) = apply_upserts(caller, &info.id, &changed) {
                on_event(format!("Sync push error: {err}"));
                continue;
            }
            for sc in &changed {
                on_event(format!("Synced {} [{}]", sc.display_path(), sc.class_name));
            }
        }
        if !removed.is_empty() {
            if let Err(err) = apply_deletes(caller, &info.id, &removed) {
                on_event(format!("Sync delete error: {err}"));
                continue;
            }
            for rem in &removed {
                on_event(format!(
                    "Deleted {} [{}] from Studio",
                    rem.display_path(),
                    rem.class_name
                ));
            }
        }
        prev = curr_map;
    }
    Ok(())
}

fn meta_changed(local_meta: Option<&ScriptMeta>, remote: &ScriptFile) -> bool {
    let Some(lm) = local_meta else {
        return false;
    };
    let rm = remote.to_meta().unwrap_or_default();
    serde_json::to_string(lm).ok() != serde_json::to_string(&rm).ok()
}

fn count_lines(s: &str) -> usize {
    if s.is_empty() {
        0
    } else {
        s.matches('\n').count() + 1
    }
}

fn sort_diff_entries(entries: &mut [DiffEntry]) {
    entries.sort_by(|a, b| {
        a.display_path()
            .cmp(&b.display_path())
            .then_with(|| a.class_name.cmp(&b.class_name))
    });
}

fn build_snippet_diff(old_text: &str, new_text: &str, max_lines: usize) -> String {
    let old_lines: Vec<&str> = old_text.split('\n').collect();
    let new_lines: Vec<&str> = new_text.split('\n').collect();
    let mut prefix = 0;
    while prefix < old_lines.len() && prefix < new_lines.len() && old_lines[prefix] == new_lines[prefix] {
        prefix += 1;
    }
    let mut old_end = old_lines.len();
    let mut new_end = new_lines.len();
    while old_end > prefix && new_end > prefix && old_lines[old_end - 1] == new_lines[new_end - 1] {
        old_end -= 1;
        new_end -= 1;
    }
    let mut out = vec![format!(
        "@@ -{},{} +{},{} @@",
        prefix + 1,
        old_end - prefix,
        prefix + 1,
        new_end - prefix
    )];
    for line in &old_lines[prefix..old_end] {
        if out.len() >= max_lines {
            break;
        }
        out.push(format!("-{line}"));
    }
    for line in &new_lines[prefix..new_end] {
        if out.len() >= max_lines {
            break;
        }
        out.push(format!("+{line}"));
    }
    if out.len() >= max_lines {
        out.push("... (diff truncated)".into());
    }
    out.join("\n")
}

pub fn format_diff(res: &DiffResult) -> String {
    let mut b = String::new();
    b.push_str(&format!(
        "Diff between {} and Studio {:?}:\n",
        res.project_dir, res.studio_name
    ));
    b.push_str(&format!(
        "  +{} local-only (to create), ~{} modified, -{} studio-only, ={} unchanged\n",
        res.added.len(),
        res.modified.len(),
        res.deleted.len(),
        res.unchanged
    ));
    for e in &res.added {
        b.push_str(&format!(
            "  + {} [{}] ({} lines)\n",
            e.display_path(),
            e.class_name,
            e.local_lines
        ));
    }
    for e in &res.modified {
        let meta_note = if e.meta_changed { ", meta changed" } else { "" };
        b.push_str(&format!(
            "  ~ {} [{}] ({} -> {} lines{})\n",
            e.display_path(),
            e.class_name,
            e.studio_lines,
            e.local_lines,
            meta_note
        ));
        if !e.patch.is_empty() {
            for line in e.patch.lines() {
                b.push_str(&format!("      {line}\n"));
            }
        }
    }
    for e in &res.deleted {
        b.push_str(&format!(
            "  - {} [{}] ({} lines, only in Studio)\n",
            e.display_path(),
            e.class_name,
            e.studio_lines
        ));
    }
    b.trim_end_matches('\n').to_string()
}

pub fn format_push(res: &PushResult) -> String {
    let verb = if res.dry_run {
        "[dry-run] Would push"
    } else {
        "Pushed"
    };
    let mut b = format!(
        "{verb} to Studio {:?} from {}: {} created, {} updated, {} deleted, {} unchanged",
        res.studio_name, res.project_dir, res.created, res.updated, res.deleted, res.unchanged
    );
    if !res.dry_run && res.batches > 0 {
        b.push_str(&format!(" ({} Studio batches)", res.batches));
    }
    let limit = res.paths.len().min(30);
    for p in &res.paths[..limit] {
        b.push_str(&format!("\n  {p}"));
    }
    if res.paths.len() > limit {
        b.push_str(&format!("\n  ... and {} more", res.paths.len() - limit));
    }
    b
}

pub struct SyncTools {
    caller: Arc<dyn ToolCaller>,
}

impl SyncTools {
    pub fn new(caller: Arc<dyn ToolCaller>) -> Self {
        Self { caller }
    }
}

impl ToolHandler for SyncTools {
    fn handles(&self, name: &str) -> bool {
        name == DIFF_TOOL_NAME || name == PUSH_TOOL_NAME
    }

    fn definitions(&self) -> Vec<ToolDefinition> {
        vec![
            ToolDefinition {
                name: DIFF_TOOL_NAME.into(),
                description: Some(
                    "Compare local .luau scripts and metadata under <project_dir>/src against live Roblox Studio scripts."
                        .into(),
                ),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "studio_id": { "type": "string" },
                        "project_dir": { "type": "string", "description": "Local project directory. Defaults to ./roblox-place." },
                        "services": { "type": "array", "items": { "type": "string" } },
                        "paths": { "type": "array", "items": { "type": "string" } },
                        "max_depth": { "type": "integer", "minimum": 1, "maximum": studio::MAX_ALLOWED_DEPTH },
                        "include_patch": { "type": "boolean", "description": "Include inline diff snippets (default true)." }
                    }
                }),
                annotations: Some(json!({
                    "title": "Diff Roblox Scripts",
                    "readOnlyHint": true,
                    "destructiveHint": false,
                    "idempotentHint": true,
                    "openWorldHint": false
                })),
            },
            ToolDefinition {
                name: PUSH_TOOL_NAME.into(),
                description: Some(
                    "Push local .luau edits, new scripts, and *.meta.json back into Roblox Studio with ChangeHistoryService Ctrl+Z undo."
                        .into(),
                ),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "studio_id": { "type": "string" },
                        "project_dir": { "type": "string" },
                        "services": { "type": "array", "items": { "type": "string" } },
                        "paths": { "type": "array", "items": { "type": "string" } },
                        "max_depth": { "type": "integer", "minimum": 1, "maximum": studio::MAX_ALLOWED_DEPTH },
                        "dry_run": { "type": "boolean" },
                        "delete": { "type": "boolean" },
                        "force": { "type": "boolean" }
                    }
                }),
                annotations: Some(json!({
                    "title": "Push Roblox Scripts",
                    "readOnlyHint": false,
                    "destructiveHint": false,
                    "idempotentHint": true,
                    "openWorldHint": false
                })),
            },
        ]
    }

    fn call(&self, name: &str, arguments: &Map<String, Value>) -> Result<ToolResult, String> {
        match name {
            DIFF_TOOL_NAME => {
                let res = diff(
                    self.caller.as_ref(),
                    DiffOptions {
                        studio_id: studio::arg_string(arguments, "studio_id").unwrap_or_default(),
                        project_dir: studio::arg_string(arguments, "project_dir")
                            .unwrap_or_else(|| "roblox-place".into()),
                        services: studio::arg_string_vec(arguments, "services")?.unwrap_or_default(),
                        paths: studio::arg_string_vec(arguments, "paths")?.unwrap_or_default(),
                        max_depth: studio::arg_usize(arguments, "max_depth")?
                            .unwrap_or(studio::DEFAULT_MAX_DEPTH),
                        include_patch: studio::arg_bool(arguments, "include_patch")?.unwrap_or(true),
                    },
                )?;
                Ok(text_result(format_diff(&res), false))
            }
            PUSH_TOOL_NAME => {
                let res = push(
                    self.caller.as_ref(),
                    PushOptions {
                        studio_id: studio::arg_string(arguments, "studio_id").unwrap_or_default(),
                        project_dir: studio::arg_string(arguments, "project_dir")
                            .unwrap_or_else(|| "roblox-place".into()),
                        services: studio::arg_string_vec(arguments, "services")?.unwrap_or_default(),
                        paths: studio::arg_string_vec(arguments, "paths")?.unwrap_or_default(),
                        max_depth: studio::arg_usize(arguments, "max_depth")?
                            .unwrap_or(studio::DEFAULT_MAX_DEPTH),
                        dry_run: studio::arg_bool(arguments, "dry_run")?.unwrap_or(false),
                        delete: studio::arg_bool(arguments, "delete")?.unwrap_or(false),
                        force: studio::arg_bool(arguments, "force")?.unwrap_or(false),
                    },
                )?;
                Ok(text_result(format_push(&res), false))
            }
            _ => Err(format!("unknown sync tool: {name}")),
        }
    }
}
