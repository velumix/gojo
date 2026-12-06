use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::logging;
use crate::platform;
use crate::protocol::{
    self, id_key, same_id, text_result, Message, RpcError, ToolCaller, ToolDefinition, ToolHandler,
    ToolResult,
};

const STARTUP_TIMEOUT: Duration = Duration::from_secs(8);
const TOOL_TIMEOUT: Duration = Duration::from_secs(45);

fn default_init_params() -> Value {
    json!({
        "protocolVersion": "2024-11-05",
        "capabilities": {},
        "clientInfo": {
            "name": "gojo",
            "version": env!("CARGO_PKG_VERSION")
        }
    })
}

pub fn mcp_bat_path() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(base).join("Roblox").join("mcp.bat"))
}

pub struct McpProcess {
    child: Mutex<Option<Child>>,
    stdin: Mutex<Option<Box<dyn Write + Send>>>,
    rx: Mutex<mpsc::Receiver<Result<String, String>>>,
    exited: Arc<AtomicBool>,
    call_lock: Mutex<()>,
    next_id: AtomicI64,
}

impl McpProcess {
    pub fn start() -> Result<Self, String> {
        let bat = mcp_bat_path().ok_or_else(|| "LOCALAPPDATA is not set".to_string())?;
        if !bat.exists() {
            return Err(format!(
                "Roblox MCP launcher not found at {} (is Roblox Studio installed?)",
                bat.display()
            ));
        }

        let mut cmd = platform::hidden_command("cmd.exe");
        cmd.args(["/c", "cd /d %LOCALAPPDATA%\\Roblox && .\\mcp.bat"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("launch mcp.bat: {e}"))?;

        let stdin: ChildStdin = child
            .stdin
            .take()
            .ok_or_else(|| "open MCP stdin pipe failed".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "open MCP stdout pipe failed".to_string())?;

        Ok(Self::from_parts(Some(child), Box::new(stdin), Box::new(stdout)))
    }

    #[allow(dead_code)]
    pub fn from_streams(
        stdin: Box<dyn Write + Send>,
        stdout: Box<dyn Read + Send>,
    ) -> Self {
        Self::from_parts(None, stdin, stdout)
    }

    fn from_parts(
        child: Option<Child>,
        stdin: Box<dyn Write + Send>,
        stdout: Box<dyn Read + Send>,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        let exited = Arc::new(AtomicBool::new(false));
        let exited_clone = Arc::clone(&exited);

        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) => {
                        exited_clone.store(true, Ordering::SeqCst);
                        let _ = tx.send(Err("EOF".into()));
                        break;
                    }
                    Ok(_) => {
                        if tx.send(Ok(line.clone())).is_err() {
                            break;
                        }
                    }
                    Err(e) => {
                        exited_clone.store(true, Ordering::SeqCst);
                        let _ = tx.send(Err(e.to_string()));
                        break;
                    }
                }
            }
        });

        Self {
            child: Mutex::new(child),
            stdin: Mutex::new(Some(stdin)),
            rx: Mutex::new(rx),
            exited,
            call_lock: Mutex::new(()),
            next_id: AtomicI64::new(2),
        }
    }

    pub fn write_raw_line(&self, line: &[u8]) -> Result<(), String> {
        let mut guard = self.stdin.lock().map_err(|_| "stdin lock poisoned".to_string())?;
        let writer = guard
            .as_mut()
            .ok_or_else(|| "MCP stdin closed".to_string())?;
        writer.write_all(line).map_err(|e| e.to_string())?;
        writer.flush().map_err(|e| e.to_string())
    }

    pub fn write_message(&self, msg: &Message) -> Result<(), String> {
        let mut data = serde_json::to_vec(msg).map_err(|e| e.to_string())?;
        data.push(b'\n');
        self.write_raw_line(&data)
    }

    pub fn read_line_timeout(&self, timeout: Duration) -> Result<String, String> {
        let rx = self.rx.lock().map_err(|_| "rx lock poisoned".to_string())?;
        match rx.recv_timeout(timeout) {
            Ok(Ok(line)) => Ok(line),
            Ok(Err(e)) => Err(e),
            Err(mpsc::RecvTimeoutError::Timeout) => Err("timed out".into()),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err("MCP process exited".into()),
        }
    }

    pub fn read_line_blocking(&self) -> Result<String, String> {
        let rx = self.rx.lock().map_err(|_| "rx lock poisoned".to_string())?;
        match rx.recv() {
            Ok(Ok(line)) => Ok(line),
            Ok(Err(e)) => Err(e),
            Err(_) => Err("EOF".into()),
        }
    }

    pub fn initialize(&self) -> Result<(), String> {
        self.initialize_with_params(Some(default_init_params()), true)
    }

    pub fn initialize_with_params(
        &self,
        params: Option<Value>,
        send_initialized: bool,
    ) -> Result<(), String> {
        let _guard = self.call_lock.lock().map_err(|_| "call lock poisoned")?;
        let id = json!(1);
        let init_msg = Message {
            jsonrpc: "2.0".into(),
            id: Some(id.clone()),
            method: Some("initialize".into()),
            params: Some(params.unwrap_or_else(default_init_params)),
            result: None,
            error: None,
        };
        self.write_message(&init_msg)
            .map_err(|e| format!("send MCP initialize: {e}"))?;

        let response = self
            .read_response_locked(&id, STARTUP_TIMEOUT)
            .map_err(|e| format!("read MCP initialize: {e}"))?;
        if let Some(err) = response.error {
            return Err(format!("MCP initialize failed: {}", err.message));
        }

        if send_initialized {
            let notif = Message {
                jsonrpc: "2.0".into(),
                id: None,
                method: Some("notifications/initialized".into()),
                params: Some(json!({})),
                result: None,
                error: None,
            };
            self.write_message(&notif)
                .map_err(|e| format!("send MCP initialized notification: {e}"))?;
        }
        Ok(())
    }

    pub fn list_tools(&self) -> Result<Vec<ToolDefinition>, String> {
        let _guard = self.call_lock.lock().map_err(|_| "call lock poisoned")?;
        let id = json!(self.next_id.fetch_add(1, Ordering::SeqCst));
        let req = Message {
            jsonrpc: "2.0".into(),
            id: Some(id.clone()),
            method: Some("tools/list".into()),
            params: Some(json!({})),
            result: None,
            error: None,
        };
        self.write_message(&req)
            .map_err(|e| format!("send tools/list: {e}"))?;
        let resp = self
            .read_response_locked(&id, TOOL_TIMEOUT)
            .map_err(|e| format!("read tools/list response: {e}"))?;
        if let Some(err) = resp.error {
            return Err(format!("tools/list failed: {}", err.message));
        }
        let result_val = resp
            .result
            .ok_or_else(|| "tools/list returned empty result".to_string())?;
        #[derive(serde::Deserialize)]
        struct ToolList {
            #[serde(default)]
            tools: Vec<ToolDefinition>,
        }
        let parsed: ToolList =
            serde_json::from_value(result_val).map_err(|e| format!("parse tools/list: {e}"))?;
        Ok(parsed.tools)
    }

    fn read_response_locked(&self, expected_id: &Value, timeout: Duration) -> Result<Message, String> {
        let deadline = Instant::now() + timeout;
        loop {
            let now = Instant::now();
            if now >= deadline {
                return Err("timed out".into());
            }
            let remaining = deadline - now;
            let line = self.read_line_timeout(remaining)?;
            if let Ok(msg) = serde_json::from_str::<Message>(&line) {
                if same_id(msg.id.as_ref(), Some(expected_id)) {
                    return Ok(msg);
                }
            }
        }
    }

    pub fn exited(&self) -> bool {
        if self.exited.load(Ordering::SeqCst) {
            return true;
        }
        if let Ok(mut guard) = self.child.lock() {
            if let Some(child) = guard.as_mut() {
                if let Ok(Some(_)) = child.try_wait() {
                    self.exited.store(true, Ordering::SeqCst);
                    return true;
                }
            }
        }
        false
    }

    pub fn close_stdin(&self) {
        if let Ok(mut guard) = self.stdin.lock() {
            *guard = None;
        }
    }

    pub fn close(&self) {
        self.close_stdin();
        if let Ok(mut guard) = self.child.lock() {
            if let Some(mut child) = guard.take() {
                platform::stop_process_tree(&mut child);
            }
        }
        self.exited.store(true, Ordering::SeqCst);
    }
}

impl Drop for McpProcess {
    fn drop(&mut self) {
        self.close();
    }
}

impl ToolCaller for McpProcess {
    fn call_tool(&self, name: &str, arguments: Map<String, Value>) -> Result<ToolResult, String> {
        let _guard = self.call_lock.lock().map_err(|_| "call lock poisoned")?;
        let id = json!(self.next_id.fetch_add(1, Ordering::SeqCst));
        let req = Message {
            jsonrpc: "2.0".into(),
            id: Some(id.clone()),
            method: Some("tools/call".into()),
            params: Some(json!({
                "name": name,
                "arguments": Value::Object(arguments),
            })),
            result: None,
            error: None,
        };
        self.write_message(&req)
            .map_err(|e| format!("send {name}: {e}"))?;
        let resp = self
            .read_response_locked(&id, TOOL_TIMEOUT)
            .map_err(|e| format!("read {name} response: {e}"))?;
        parse_tool_result(name, resp)
    }
}

pub fn parse_tool_result(name: &str, response: Message) -> Result<ToolResult, String> {
    if let Some(err) = response.error {
        return Err(format!("{name} failed: {}", err.message));
    }
    let result_val = response
        .result
        .ok_or_else(|| format!("{name} returned empty result"))?;
    let result: ToolResult =
        serde_json::from_value(result_val).map_err(|e| format!("parse {name} result: {e}"))?;
    if result.is_error {
        let msg = result
            .content
            .iter()
            .find(|b| b.kind == "text")
            .and_then(|b| b.text.as_deref())
            .filter(|t| !t.is_empty())
            .unwrap_or("");
        if !msg.is_empty() {
            return Err(format!("{name} returned an error: {msg}"));
        }
        return Err(format!("{name} returned an error"));
    }
    Ok(result)
}

pub type ProcessFactory = Arc<dyn Fn() -> Result<McpProcess, String> + Send + Sync>;

struct InitState {
    params: Option<Value>,
    seen_init: bool,
    seen_initialized: bool,
}

pub struct McpProxy {
    process: Mutex<Option<Arc<McpProcess>>>,
    factory: Mutex<Option<ProcessFactory>>,
    reconnect_delay: Duration,
    handler: Mutex<Option<Arc<dyn ToolHandler>>>,
    list_ids: Mutex<HashSet<String>>,
    pending: Mutex<HashMap<String, mpsc::Sender<Message>>>,
    next_id: AtomicI64,
    init_state: Mutex<InitState>,
    client_closed: AtomicBool,
}

impl McpProxy {
    pub fn new(process: McpProcess) -> Arc<Self> {
        Arc::new(Self {
            process: Mutex::new(Some(Arc::new(process))),
            factory: Mutex::new(None),
            reconnect_delay: Duration::from_secs(2),
            handler: Mutex::new(None),
            list_ids: Mutex::new(HashSet::new()),
            pending: Mutex::new(HashMap::new()),
            next_id: AtomicI64::new(-1),
            init_state: Mutex::new(InitState {
                params: None,
                seen_init: false,
                seen_initialized: false,
            }),
            client_closed: AtomicBool::new(false),
        })
    }

    pub fn set_handler(&self, handler: Arc<dyn ToolHandler>) {
        if let Ok(mut g) = self.handler.lock() {
            *g = Some(handler);
        }
    }

    pub fn set_process_factory(&self, factory: ProcessFactory) {
        if let Ok(mut g) = self.factory.lock() {
            *g = Some(factory);
        }
    }

    fn current_process(&self) -> Option<Arc<McpProcess>> {
        self.process.lock().ok().and_then(|g| g.clone())
    }

    fn set_process(&self, proc: Option<Arc<McpProcess>>) {
        if let Ok(mut g) = self.process.lock() {
            *g = proc;
        }
    }

    fn handler(&self) -> Option<Arc<dyn ToolHandler>> {
        self.handler.lock().ok().and_then(|g| g.clone())
    }

    fn factory(&self) -> Option<ProcessFactory> {
        self.factory.lock().ok().and_then(|g| g.clone())
    }

    pub fn run<R, W>(self: &Arc<Self>, input: R, output: W) -> Result<(), String>
    where
        R: Read + Send + 'static,
        W: Write + Send + 'static,
    {
        let output = Arc::new(Mutex::new(output));
        let p_in = Arc::clone(self);
        let out_in = Arc::clone(&output);
        let p_out = Arc::clone(self);
        let out_out = Arc::clone(&output);

        let (done_tx, done_rx) = mpsc::channel();
        let tx_in = done_tx.clone();
        let tx_out = done_tx;

        let h_out = thread::spawn(move || {
            let res = p_out.relay_output(out_out);
            let _ = tx_out.send(res);
        });
        let h_in = thread::spawn(move || {
            let res = p_in.relay_input(input, out_in);
            let _ = tx_in.send(res);
        });

        let first = done_rx.recv().unwrap_or(Ok(()));
        self.client_closed.store(true, Ordering::SeqCst);
        if let Some(proc) = self.current_process() {
            proc.close();
        }
        let _ = h_in.join();
        let _ = h_out.join();
        first
    }

    fn relay_input<R: Read, W: Write + Send + 'static>(
        self: &Arc<Self>,
        input: R,
        output: Arc<Mutex<W>>,
    ) -> Result<(), String> {
        let mut reader = BufReader::new(input);
        let mut line = String::new();
        let mut workers = Vec::new();

        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {}
                Err(e) => {
                    self.client_closed.store(true, Ordering::SeqCst);
                    if let Some(p) = self.current_process() {
                        p.close_stdin();
                    }
                    return Err(e.to_string());
                }
            }

            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }

            let parsed: Option<Message> = serde_json::from_str(trimmed).ok();
            if let Some(msg) = &parsed {
                match msg.method.as_deref() {
                    Some("initialize") => {
                        if let Ok(mut st) = self.init_state.lock() {
                            st.params = msg.params.clone();
                            st.seen_init = true;
                        }
                    }
                    Some("notifications/initialized") => {
                        if let Ok(mut st) = self.init_state.lock() {
                            st.seen_initialized = true;
                        }
                    }
                    Some("tools/list") => {
                        if let Some(k) = id_key(msg.id.as_ref()) {
                            if let Ok(mut ids) = self.list_ids.lock() {
                                ids.insert(k);
                            }
                        }
                    }
                    Some("tools/call") => {
                        if let Some((name, arguments)) = parse_tool_call(msg.params.as_ref()) {
                            if let Some(handler) = self.handler() {
                                if handler.handles(&name) {
                                    logging::log_line(format!("MCP tool call: {name}"));
                                    let req_id = msg.id.clone();
                                    let out_clone = Arc::clone(&output);
                                    let h_clone = Arc::clone(&handler);
                                    workers.push(thread::spawn(move || {
                                        let res = match h_clone.call(&name, &arguments) {
                                            Ok(r) => r,
                                            Err(err) => text_result(err, true),
                                        };
                                        let resp = Message {
                                            jsonrpc: "2.0".into(),
                                            id: req_id,
                                            method: None,
                                            params: None,
                                            result: serde_json::to_value(&res).ok(),
                                            error: None,
                                        };
                                        write_output(&out_clone, &must_json_line(&resp));
                                    }));
                                    continue;
                                }
                            }
                        }
                    }
                    _ => {}
                }
                log_mcp_request(msg);
            }

            let mut forwarded = trimmed.as_bytes().to_vec();
            forwarded.push(b'\n');
            let write_res = match self.current_process() {
                Some(proc) => proc.write_raw_line(&forwarded),
                None => Err("MCP process is unavailable".into()),
            };

            if let Err(err) = write_res {
                if self.factory().is_none() || self.client_closed.load(Ordering::SeqCst) {
                    self.client_closed.store(true, Ordering::SeqCst);
                    return Err(err);
                }
                if let Some(msg) = parsed {
                    if id_key(msg.id.as_ref()).is_some() {
                        let resp = Message {
                            jsonrpc: "2.0".into(),
                            id: msg.id,
                            method: None,
                            params: None,
                            result: None,
                            error: Some(RpcError {
                                code: -32000,
                                message: "Roblox Studio MCP is reconnecting; please retry".into(),
                            }),
                        };
                        write_output(&output, &must_json_line(&resp));
                    }
                }
            }
        }

        self.client_closed.store(true, Ordering::SeqCst);
        if let Some(p) = self.current_process() {
            p.close_stdin();
        }
        for w in workers {
            let _ = w.join();
        }
        Ok(())
    }

    fn relay_output<W: Write>(self: &Arc<Self>, output: Arc<Mutex<W>>) -> Result<(), String> {
        loop {
            let proc = match self.current_process() {
                Some(p) => p,
                None => {
                    if self.factory().is_none() || self.client_closed.load(Ordering::SeqCst) {
                        return Ok(());
                    }
                    if !self.reconnect() {
                        return Ok(());
                    }
                    continue;
                }
            };

            match proc.read_line_blocking() {
                Ok(line) => {
                    if let Ok(msg) = serde_json::from_str::<Message>(&line) {
                        if self.deliver_pending(msg) {
                            continue;
                        }
                    }
                    let merged = self.merge_tool_list(line.as_bytes());
                    write_output(&output, &merged);
                }
                Err(err) => {
                    self.fail_all_pending("Roblox MCP disconnected");
                    if self.factory().is_none() || self.client_closed.load(Ordering::SeqCst) {
                        return Ok(());
                    }
                    logging::log_line(format!(
                        "Roblox MCP stream ended ({err}); attempting auto-reconnect"
                    ));
                    proc.close();
                    self.set_process(None);
                    if !self.reconnect() {
                        return Err(err);
                    }
                }
            }
        }
    }

    fn reconnect(&self) -> bool {
        let Some(factory) = self.factory() else {
            return false;
        };
        while !self.client_closed.load(Ordering::SeqCst) {
            match factory() {
                Ok(next_proc) => {
                    let (need_init, params, send_init) = if let Ok(st) = self.init_state.lock() {
                        (st.seen_init, st.params.clone(), st.seen_initialized)
                    } else {
                        (false, None, false)
                    };
                    let mut ok = true;
                    if need_init {
                        if let Err(err) = next_proc.initialize_with_params(params, send_init) {
                            logging::log_line(format!(
                                "Roblox MCP reconnect handshake failed: {err}"
                            ));
                            next_proc.close();
                            ok = false;
                        }
                    }
                    if ok {
                        self.set_process(Some(Arc::new(next_proc)));
                        logging::log_line("Roblox MCP reconnected");
                        return true;
                    }
                }
                Err(err) => {
                    logging::log_line(format!("Roblox MCP reconnect launch failed: {err}"));
                }
            }
            thread::sleep(self.reconnect_delay);
        }
        false
    }

    fn deliver_pending(&self, msg: Message) -> bool {
        let Some(key) = id_key(msg.id.as_ref()) else {
            return false;
        };
        let tx = if let Ok(mut pending) = self.pending.lock() {
            pending.remove(&key)
        } else {
            None
        };
        if let Some(tx) = tx {
            let _ = tx.send(msg);
            true
        } else {
            false
        }
    }

    fn fail_all_pending(&self, reason: &str) {
        if let Ok(mut pending) = self.pending.lock() {
            for (_, tx) in pending.drain() {
                let _ = tx.send(Message {
                    jsonrpc: "2.0".into(),
                    id: None,
                    method: None,
                    params: None,
                    result: None,
                    error: Some(RpcError {
                        code: -32000,
                        message: reason.into(),
                    }),
                });
            }
        }
    }

    fn take_list_request(&self, id: Option<&Value>) -> bool {
        let Some(key) = id_key(id) else {
            return false;
        };
        if let Ok(mut ids) = self.list_ids.lock() {
            ids.remove(&key)
        } else {
            false
        }
    }

    fn merge_tool_list(&self, line: &[u8]) -> Vec<u8> {
        let Some(handler) = self.handler() else {
            return ensure_newline(line);
        };
        let Ok(mut envelope) = serde_json::from_slice::<Value>(line) else {
            return ensure_newline(line);
        };
        if !self.take_list_request(envelope.get("id")) {
            return ensure_newline(line);
        }
        let Some(tools_arr) = envelope
            .get_mut("result")
            .and_then(|r| r.get_mut("tools"))
            .and_then(|t| t.as_array_mut())
        else {
            return ensure_newline(line);
        };

        let mut existing: HashSet<String> = tools_arr
            .iter()
            .filter_map(|v| v.get("name").and_then(|n| n.as_str()).map(|s| s.to_string()))
            .collect();

        for def in handler.definitions() {
            if existing.insert(def.name.clone()) {
                if let Ok(val) = serde_json::to_value(&def) {
                    tools_arr.push(val);
                }
            }
        }

        match serde_json::to_vec(&envelope) {
            Ok(mut out) => {
                out.push(b'\n');
                out
            }
            Err(_) => ensure_newline(line),
        }
    }
}

impl ToolCaller for McpProxy {
    fn call_tool(&self, name: &str, arguments: Map<String, Value>) -> Result<ToolResult, String> {
        let proc = self
            .current_process()
            .ok_or_else(|| "MCP process is unavailable".to_string())?;

        let raw_id = json!(self.next_id.fetch_sub(1, Ordering::SeqCst));
        let key = protocol::id_key(Some(&raw_id)).unwrap_or_default();
        let (tx, rx) = mpsc::channel();
        if let Ok(mut pending) = self.pending.lock() {
            pending.insert(key.clone(), tx);
        }

        let req = Message {
            jsonrpc: "2.0".into(),
            id: Some(raw_id),
            method: Some("tools/call".into()),
            params: Some(json!({
                "name": name,
                "arguments": Value::Object(arguments),
            })),
            result: None,
            error: None,
        };

        if let Err(err) = proc.write_message(&req) {
            if let Ok(mut pending) = self.pending.lock() {
                pending.remove(&key);
            }
            return Err(format!("send {name}: {err}"));
        }

        let resp = match rx.recv_timeout(TOOL_TIMEOUT) {
            Ok(r) => r,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let Ok(mut pending) = self.pending.lock() {
                    pending.remove(&key);
                }
                return Err(format!("{name} timed out"));
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(format!("{name} stopped before returning a response"));
            }
        };
        parse_tool_result(name, resp)
    }
}

fn parse_tool_call(params: Option<&Value>) -> Option<(String, Map<String, Value>)> {
    let obj = params?.as_object()?;
    let name = obj.get("name")?.as_str()?.to_string();
    if name.is_empty() {
        return None;
    }
    let args = obj
        .get("arguments")
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();
    Some((name, args))
}

fn log_mcp_request(msg: &Message) {
    let Some(method) = msg.method.as_deref() else {
        return;
    };
    if method == "tools/call" {
        if let Some((name, _)) = parse_tool_call(msg.params.as_ref()) {
            logging::log_line(format!("MCP tool call: {name}"));
            return;
        }
    }
    logging::log_line(format!("MCP request: {method}"));
}

fn write_output<W: Write>(output: &Arc<Mutex<W>>, data: &[u8]) {
    if let Ok(mut w) = output.lock() {
        let _ = w.write_all(data);
        let _ = w.flush();
    }
}

fn must_json_line(msg: &Message) -> Vec<u8> {
    match serde_json::to_vec(msg) {
        Ok(mut v) => {
            v.push(b'\n');
            v
        }
        Err(_) => b"{\"jsonrpc\":\"2.0\",\"id\":0,\"result\":{\"isError\":true}}\n".to_vec(),
    }
}

fn ensure_newline(line: &[u8]) -> Vec<u8> {
    let mut out = line.to_vec();
    if !out.ends_with(b"\n") {
        out.push(b'\n');
    }
    out
}

/// Runs stdio MCP proxy using std::io::stdin() and std::io::stdout().
pub fn run_stdio_proxy(handler_builder: impl FnOnce(Arc<McpProxy>) -> Arc<dyn ToolHandler>) -> Result<(), String> {
    let process = McpProcess::start()?;
    let proxy = McpProxy::new(process);
    proxy.set_process_factory(Arc::new(McpProcess::start));
    let handler = handler_builder(Arc::clone(&proxy));
    let tool_count = handler.definitions().len();
    proxy.set_handler(handler);

    logging::log_line(format!(
        "Gojo MCP proxy v{} started ({tool_count} local Gojo tools registered)",
        env!("CARGO_PKG_VERSION")
    ));
    let res = proxy.run(io::stdin(), io::stdout());
    logging::log_line("Gojo MCP proxy stopped");
    res
}
