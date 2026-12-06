use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::banner;
use crate::logging;
use crate::mcp::McpProcess;
use crate::platform;
use crate::studio::{self, StudioInfo};

pub const STUDIO_PROCESS_NAME: &str = "RobloxStudioBeta.exe";

#[derive(Debug, Clone)]
pub struct SupervisorState {
    pub status_text: String,
    pub studio_process_running: bool,
    pub mcp_connected: bool,
    pub native_tool_count: usize,
    pub studios: Vec<StudioInfo>,
    pub last_error: String,
}

impl Default for SupervisorState {
    fn default() -> Self {
        Self {
            status_text: "Waiting for Roblox Studio".into(),
            studio_process_running: false,
            mcp_connected: false,
            native_tool_count: 0,
            studios: Vec::new(),
            last_error: String::new(),
        }
    }
}

/// Runs the background Studio watcher loop until `stop_flag` is set.
/// Maintains a live `McpProcess` connection, prints the Studio Output banner on
/// connect (with retries), and publishes live state into `shared_state`.
pub fn run_watcher_loop(
    stop_flag: Arc<AtomicBool>,
    shared_state: Arc<Mutex<SupervisorState>>,
    on_status: Option<Arc<dyn Fn(&str) + Send + Sync>>,
) {
    let poll_interval = Duration::from_secs(2);
    let retry_interval = Duration::from_secs(5);

    let set_status = |text: &str, updater: &dyn Fn(&mut SupervisorState)| {
        if let Ok(mut st) = shared_state.lock() {
            st.status_text = text.to_string();
            updater(&mut st);
        }
        if let Some(cb) = &on_status {
            cb(text);
        }
    };

    set_status("Waiting for Roblox Studio", &|_| {});

    let mut process: Option<McpProcess> = None;
    let mut next_attempt = Instant::now();
    let mut last_start_error = String::new();
    let mut studio_was_open = false;

    while !stop_flag.load(Ordering::Relaxed) {
        let studio_open = platform::is_process_running(STUDIO_PROCESS_NAME);
        if studio_open != studio_was_open {
            if studio_open {
                logging::log_line("Roblox Studio detected");
                set_status("Connecting to Roblox Studio...", &|st| {
                    st.studio_process_running = true;
                });
            } else {
                logging::log_line("Roblox Studio closed");
                set_status("Waiting for Roblox Studio", &|st| {
                    st.studio_process_running = false;
                    st.mcp_connected = false;
                    st.studios.clear();
                });
            }
            studio_was_open = studio_open;
        }

        if studio_open && process.is_none() && Instant::now() >= next_attempt {
            match connect_studio(&stop_flag) {
                Ok((proc, native_count, studios, place_name)) => {
                    last_start_error.clear();
                    let label = if !place_name.is_empty() {
                        format!("Connected ({place_name})")
                    } else {
                        "Connected to Roblox Studio".into()
                    };
                    set_status(&label, &|st| {
                        st.studio_process_running = true;
                        st.mcp_connected = true;
                        st.native_tool_count = native_count;
                        st.studios = studios.clone();
                        st.last_error.clear();
                    });
                    process = Some(proc);
                }
                Err(err) => {
                    if err != last_start_error {
                        logging::log_line(format!(
                            "Roblox MCP unavailable: {err} (retrying in {}s)",
                            retry_interval.as_secs()
                        ));
                        last_start_error = err.clone();
                    }
                    set_status("Retrying Studio connection...", &|st| {
                        st.studio_process_running = true;
                        st.mcp_connected = false;
                        st.last_error = err.clone();
                    });
                    next_attempt = Instant::now() + retry_interval;
                }
            }
        }

        if let Some(ref proc) = process {
            if proc.exited() {
                logging::log_line(format!(
                    "Roblox MCP stopped; retrying in {}s",
                    retry_interval.as_secs()
                ));
                set_status("MCP stopped; reconnecting...", &|st| {
                    st.mcp_connected = false;
                });
                process = None;
                next_attempt = Instant::now() + retry_interval;
            }
        }

        if !studio_open && process.is_some() {
            logging::log_line("Stopping Roblox MCP");
            if let Some(proc) = process.take() {
                proc.close();
            }
            set_status("Waiting for Roblox Studio", &|st| {
                st.studio_process_running = false;
                st.mcp_connected = false;
                st.studios.clear();
            });
        }

        // Sleep in small increments so stop_flag is responsive.
        let step = Duration::from_millis(200);
        let mut slept = Duration::ZERO;
        while slept < poll_interval && !stop_flag.load(Ordering::Relaxed) {
            thread::sleep(step);
            slept += step;
        }
    }

    if let Some(proc) = process.take() {
        proc.close();
    }
}

fn connect_studio(
    stop_flag: &AtomicBool,
) -> Result<(McpProcess, usize, Vec<StudioInfo>, String), String> {
    let proc = McpProcess::start()?;
    if let Err(e) = proc.initialize() {
        proc.close();
        return Err(e);
    }
    let native_count = proc.list_tools().map(|t| t.len()).unwrap_or(0);
    let place_name = match banner::print_with_target_retry(
        stop_flag,
        &proc,
        10,
        Duration::from_secs(2),
    ) {
        Ok(name) => {
            logging::log_line(format!("Studio banner printed ({name})"));
            name
        }
        Err(err) => {
            logging::log_line(format!("Studio banner skipped: {err}"));
            String::new()
        }
    };
    let studios = studio::list_studios(&proc).unwrap_or_default();
    logging::log_line("Roblox MCP connected");
    Ok((proc, native_count, studios, place_name))
}
