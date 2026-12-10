use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{Mutex, RwLock};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub command: String,
    pub args: Vec<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    #[serde(default)]
    pub transport: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerInfo {
    pub name: String,
    pub config: McpServerConfig,
    pub status: McpServerStatus,
    pub tools: Vec<McpTool>,
    pub categories: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum McpServerStatus {
    Discovered,
    Starting,
    Running,
    Stopped,
    Error(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpTool {
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub input_schema: serde_json::Value,
    pub category: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolGroup {
    pub name: String,
    pub description: String,
    pub tools: Vec<McpTool>,
}

struct ChildProcess {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

pub struct McpHub {
    servers: Arc<RwLock<HashMap<String, McpServerInfo>>>,
    #[allow(clippy::type_complexity)]
    processes: Arc<RwLock<HashMap<String, Arc<Mutex<Option<ChildProcess>>>>>>,
    discovery_paths: Vec<PathBuf>,
}

impl Default for McpHub {
    fn default() -> Self {
        Self::new()
    }
}

impl McpHub {
    pub fn new() -> Self {
        let mut discovery_paths = vec![];

        if let Ok(home) = std::env::var("HOME") {
            discovery_paths.push(PathBuf::from(&home).join(".mcp"));
        }
        if let Ok(user_profile) = std::env::var("USERPROFILE") {
            discovery_paths.push(PathBuf::from(&user_profile).join(".mcp"));
        }

        discovery_paths.push(PathBuf::from("."));
        discovery_paths.push(PathBuf::from("./.mcp"));

        Self {
            servers: Arc::new(RwLock::new(HashMap::new())),
            processes: Arc::new(RwLock::new(HashMap::new())),
            discovery_paths,
        }
    }

    pub fn add_discovery_path(&mut self, path: PathBuf) {
        self.discovery_paths.push(path);
    }

    pub async fn discover(&self) -> Vec<McpServerInfo> {
        let paths = self.discovery_paths.clone();
        tokio::task::spawn_blocking(move || {
            let mut discovered = Vec::new();

            for path in &paths {
                if !path.exists() {
                    continue;
                }

                let entries = match std::fs::read_dir(path) {
                    Ok(e) => e,
                    Err(_) => continue,
                };

                for entry in entries.flatten() {
                    let file_path = entry.path();
                    if file_path.extension().is_some_and(|e| e == "json") {
                        if let Ok(content) = std::fs::read_to_string(&file_path) {
                            if let Ok(config) = serde_json::from_str::<serde_json::Value>(&content)
                            {
                                if let Some(mcp_servers) =
                                    config.get("mcpServers").and_then(|v| v.as_object())
                                {
                                    for (name, server_config) in mcp_servers {
                                        let cmd = server_config
                                            .get("command")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("")
                                            .to_string();
                                        let args: Vec<String> = server_config
                                            .get("args")
                                            .and_then(|v| v.as_array())
                                            .map(|arr| {
                                                arr.iter()
                                                    .filter_map(|v| v.as_str().map(String::from))
                                                    .collect()
                                            })
                                            .unwrap_or_default();

                                        if !cmd.is_empty() {
                                            discovered.push(McpServerInfo {
                                                name: name.clone(),
                                                config: McpServerConfig {
                                                    command: cmd,
                                                    args,
                                                    env: HashMap::new(),
                                                    transport: "stdio".to_string(),
                                                },
                                                status: McpServerStatus::Discovered,
                                                tools: vec![],
                                                categories: vec!["discovered".to_string()],
                                            });
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            discovered
        })
        .await
        .unwrap_or_default()
    }

    pub async fn register(
        &self,
        name: String,
        config: McpServerConfig,
    ) -> Result<McpServerInfo, String> {
        let mut servers = self.servers.write().await;

        let info = McpServerInfo {
            name: name.clone(),
            config,
            status: McpServerStatus::Discovered,
            tools: vec![],
            categories: vec![],
        };

        servers.insert(name, info.clone());
        Ok(info)
    }

    pub async fn unregister(&self, name: &str) -> Result<(), String> {
        self.stop_server(name).await?;
        let mut servers = self.servers.write().await;
        servers.remove(name);
        Ok(())
    }

    pub async fn start_server(&self, name: &str) -> Result<Vec<McpTool>, String> {
        let config = {
            let servers = self.servers.read().await;
            servers.get(name).cloned()
        }
        .ok_or_else(|| format!("Server not found: {}", name))?;

        {
            let processes = self.processes.read().await;
            if processes.contains_key(name) {
                return Err(format!("Server already running: {}", name));
            }
        }

        let mut cmd = Command::new(&config.config.command);
        cmd.args(&config.config.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        for (key, value) in &config.config.env {
            cmd.env(key, value);
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Failed to spawn {}: {}", config.config.command, e))?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| format!("No stdin for: {}", name))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| format!("No stdout for: {}", name))?;
        if let Some(stderr) = child.stderr.take() {
            let server_name = name.to_string();
            tokio::spawn(async move {
                let mut reader = BufReader::new(stderr);
                let mut line = String::new();
                while let Ok(n) = reader.read_line(&mut line).await {
                    if n == 0 {
                        break;
                    }
                    log::debug!("MCP server '{server_name}' stderr: {}", line.trim_end());
                    line.clear();
                }
            });
        }

        let proc_state = ChildProcess {
            child,
            stdin,
            stdout: BufReader::new(stdout),
            next_id: 1,
        };

        let duplicate = {
            let mut processes = self.processes.write().await;
            if processes.contains_key(name) {
                Some(proc_state)
            } else {
                processes.insert(name.to_string(), Arc::new(Mutex::new(Some(proc_state))));
                None
            }
        };
        if let Some(mut proc_state) = duplicate {
            log::warn!("MCP server '{name}' raced on start; killing duplicate child");
            drop(proc_state.stdin);
            let _ = proc_state.child.kill().await;
            let _ = proc_state.child.wait().await;
            return Err(format!("Server already running: {}", name));
        }

        {
            let mut servers = self.servers.write().await;
            if let Some(server) = servers.get_mut(name) {
                server.status = McpServerStatus::Running;
            }
        }

        // Perform MCP initialize handshake and fetch tools/list (best-effort
        // so non-standard servers still start cleanly).
        let init_req = serde_json::json!({
            "jsonrpc": "2.0",
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "sys-mcp-hub", "version": env!("CARGO_PKG_VERSION") }
            }
        });
        if self.send_jsonrpc(name, init_req).await.is_ok() {
            let _ = self
                .send_notification(
                    name,
                    serde_json::json!({
                        "jsonrpc": "2.0",
                        "method": "notifications/initialized"
                    }),
                )
                .await;
            if let Ok(resp) = self
                .send_jsonrpc(
                    name,
                    serde_json::json!({
                        "jsonrpc": "2.0",
                        "method": "tools/list",
                        "params": {}
                    }),
                )
                .await
            {
                if let Some(arr) = resp
                    .get("result")
                    .and_then(|r| r.get("tools"))
                    .and_then(|t| t.as_array())
                {
                    let parsed: Vec<McpTool> = arr
                        .iter()
                        .filter_map(|t| {
                            let t_name = t.get("name")?.as_str()?.to_string();
                            Some(McpTool {
                                name: t_name,
                                description: t
                                    .get("description")
                                    .and_then(|d| d.as_str())
                                    .unwrap_or("")
                                    .to_string(),
                                input_schema: t
                                    .get("inputSchema")
                                    .cloned()
                                    .unwrap_or(serde_json::Value::Null),
                                category: name.to_string(),
                            })
                        })
                        .collect();
                    let mut servers = self.servers.write().await;
                    if let Some(server) = servers.get_mut(name) {
                        server.tools = parsed;
                    }
                }
            }
        }

        let tools = self.list_tools(name).await?;
        Ok(tools)
    }

    pub async fn stop_server(&self, name: &str) -> Result<(), String> {
        let child_lock = {
            let mut processes = self.processes.write().await;
            processes.remove(name)
        };

        if let Some(child_lock) = child_lock {
            // Per-server mutex is intentionally held across the write+read pair
            // so concurrent calls to the same child cannot interleave lines on its
            // stdio pipe. `self.processes` is already dropped, so other servers and
            // `stop_server` are not blocked.
            let mut child_guard = child_lock.lock().await;
            if let Some(mut proc_state) = child_guard.take() {
                // Graceful shutdown first: dropping stdin sends EOF, which is
                // the normal "we're done" signal for a stdio MCP server, so it
                // can flush and exit cleanly instead of being yanked mid-write.
                // Bounded by a timeout, then a hard kill, so a wedged child
                // can never block the caller indefinitely.
                drop(proc_state.stdin);
                match tokio::time::timeout(
                    std::time::Duration::from_secs(3),
                    proc_state.child.wait(),
                )
                .await
                {
                    Ok(Ok(status)) => {
                        log::info!("MCP server '{name}' exited gracefully ({status})");
                    }
                    Ok(Err(e)) => {
                        log::warn!("MCP server '{name}' errored while waiting ({e}); killing");
                        let _ = proc_state.child.kill().await;
                        let _ = proc_state.child.wait().await;
                    }
                    Err(_) => {
                        log::warn!("MCP server '{name}' did not exit within 3s; killing");
                        let _ = proc_state.child.kill().await;
                        let _ = proc_state.child.wait().await;
                    }
                }
            }
        }

        let mut servers = self.servers.write().await;
        if let Some(server) = servers.get_mut(name) {
            server.status = McpServerStatus::Stopped;
            server.tools.clear();
        }

        Ok(())
    }

    pub async fn list_servers(&self) -> Vec<McpServerInfo> {
        let servers = self.servers.read().await;
        servers.values().cloned().collect()
    }

    pub async fn list_tools(&self, name: &str) -> Result<Vec<McpTool>, String> {
        let servers = self.servers.read().await;
        let server = servers
            .get(name)
            .ok_or_else(|| format!("Server not found: {}", name))?;

        if server.status != McpServerStatus::Running {
            return Ok(vec![]);
        }

        Ok(server.tools.clone())
    }

    pub async fn list_all_tools(&self) -> Vec<McpTool> {
        let servers = self.servers.read().await;
        let mut all_tools = Vec::new();

        for server in servers.values() {
            if server.status == McpServerStatus::Running {
                all_tools.extend(server.tools.clone());
            }
        }

        all_tools
    }

    pub async fn get_tool_groups(&self) -> Vec<ToolGroup> {
        let servers = self.servers.read().await;
        let mut groups: HashMap<String, Vec<McpTool>> = HashMap::new();

        for server in servers.values() {
            if server.status != McpServerStatus::Running {
                continue;
            }

            for tool in &server.tools {
                groups
                    .entry(tool.category.clone())
                    .or_default()
                    .push(tool.clone());
            }
        }

        groups
            .into_iter()
            .map(|(name, tools)| ToolGroup {
                name: name.clone(),
                description: format!("Tools from {}", name),
                tools,
            })
            .collect()
    }

    pub async fn execute_tool(
        &self,
        server_name: &str,
        tool_name: &str,
        args: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let servers = self.servers.read().await;
        let server = servers
            .get(server_name)
            .ok_or_else(|| format!("Server not found: {}", server_name))?;

        if server.status != McpServerStatus::Running {
            return Err(format!("Server not running: {}", server_name));
        }

        drop(servers);

        let request = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": tool_name,
                "arguments": args
            }
        });

        let response = self.send_jsonrpc(server_name, request).await?;
        Ok(response)
    }

    async fn send_notification(
        &self,
        server_name: &str,
        notification: serde_json::Value,
    ) -> Result<(), String> {
        let child_lock = {
            let processes = self.processes.read().await;
            processes.get(server_name).cloned()
        }
        .ok_or_else(|| format!("No process for: {}", server_name))?;

        // Per-server mutex is intentionally held across the write+read pair
        // so concurrent calls to the same child cannot interleave lines on its
        // stdio pipe. `self.processes` is already dropped, so other servers and
        // `stop_server` are not blocked.
        let mut child_guard = child_lock.lock().await;
        let proc_state = child_guard
            .as_mut()
            .ok_or_else(|| format!("Process died: {}", server_name))?;

        let msg_str = serde_json::to_string(&notification).map_err(|e| e.to_string())?;
        proc_state
            .stdin
            .write_all(format!("{msg_str}\n").as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        proc_state.stdin.flush().await.map_err(|e| e.to_string())?;
        Ok(())
    }

    async fn teardown_failed_process(
        &self,
        server_name: &str,
        dead: Option<ChildProcess>,
        kill: bool,
        reason: String,
    ) {
        if let Some(mut dead_proc) = dead {
            drop(dead_proc.stdin);
            if kill {
                let _ = dead_proc.child.kill().await;
            }
            let _ = dead_proc.child.wait().await;
        }
        self.processes.write().await.remove(server_name);
        if let Some(s) = self.servers.write().await.get_mut(server_name) {
            s.status = McpServerStatus::Error(reason);
        }
    }

    async fn send_jsonrpc(
        &self,
        server_name: &str,
        mut request: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let child_lock = {
            let processes = self.processes.read().await;
            processes.get(server_name).cloned()
        }
        .ok_or_else(|| format!("No process for: {}", server_name))?;

        // Per-server mutex is intentionally held across the write+read pair
        // so concurrent calls to the same child cannot interleave lines on its
        // stdio pipe. `self.processes` is already dropped, so other servers and
        // `stop_server` are not blocked.
        let mut child_guard = child_lock.lock().await;
        let proc_state = child_guard
            .as_mut()
            .ok_or_else(|| format!("Process died: {}", server_name))?;

        let req_id = proc_state.next_id;
        proc_state.next_id += 1;
        if let Some(obj) = request.as_object_mut() {
            obj.insert("id".to_string(), serde_json::json!(req_id));
        }

        let request_str = serde_json::to_string(&request).map_err(|e| e.to_string())?;

        proc_state
            .stdin
            .write_all(format!("{request_str}\n").as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        proc_state.stdin.flush().await.map_err(|e| e.to_string())?;

        let mut response = String::new();
        let deadline = std::time::Duration::from_secs(30);
        let result = tokio::time::timeout(deadline, async {
            loop {
                response.clear();
                let n = proc_state
                    .stdout
                    .read_line(&mut response)
                    .await
                    .map_err(|e| e.to_string())?;
                if n == 0 {
                    return Err("Connection closed by MCP server".to_string());
                }
                let trimmed = response.trim();
                if trimmed.is_empty() {
                    continue;
                }
                match serde_json::from_str::<serde_json::Value>(trimmed) {
                    Ok(value) => {
                        // Skip unsolicited server notifications (no `id`) or
                        // responses for other request ids.
                        if value.get("id").and_then(|v| v.as_u64()) == Some(req_id) {
                            return Ok(value);
                        }
                        continue;
                    }
                    Err(e) => return Err(format!("Invalid JSON response: {}", e)),
                }
            }
        })
        .await;

        match result {
            Ok(Ok(val)) => Ok(val),
            Ok(Err(e)) => {
                if e == "Connection closed by MCP server" {
                    let dead = child_guard.take();
                    drop(child_guard);
                    self.teardown_failed_process(server_name, dead, false, e.clone())
                        .await;
                }
                Err(e)
            }
            Err(_) => {
                let msg = format!("MCP server '{}' timed out after 30s", server_name);
                let dead = child_guard.take();
                drop(child_guard);
                self.teardown_failed_process(server_name, dead, true, msg.clone())
                    .await;
                Err(msg)
            }
        }
    }
}

pub async fn discover_npm_mcp_servers() -> Vec<McpServerInfo> {
    let output = Command::new("npm")
        .args(["list", "-g", "--json", "--depth=0"])
        .output()
        .await;

    if let Ok(output) = output {
        if output.status.success() {
            if let Ok(json) =
                serde_json::from_str::<serde_json::Value>(&String::from_utf8_lossy(&output.stdout))
            {
                let mut servers = Vec::new();

                if let Some(dependencies) = json.get("dependencies").and_then(|v| v.as_object()) {
                    for (name, _) in dependencies {
                        if name.contains("mcp") || name.contains("-mcp") {
                            servers.push(McpServerInfo {
                                name: name.clone(),
                                config: McpServerConfig {
                                    command: "npx".to_string(),
                                    args: vec!["-y".to_string(), format!("{}@latest", name)],
                                    env: HashMap::new(),
                                    transport: "stdio".to_string(),
                                },
                                status: McpServerStatus::Discovered,
                                tools: vec![],
                                categories: vec!["npm".to_string()],
                            });
                        }
                    }
                }

                return servers;
            }
        }
    }

    vec![]
}
