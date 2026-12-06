use std::fs;

use crate::mcp::{self, McpProcess};
use crate::platform;
use crate::setup;
use crate::studio;
use crate::updater::UpdaterClient;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckStatus {
    Ok,
    Warn,
    Fail,
}

impl CheckStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            CheckStatus::Ok => "OK",
            CheckStatus::Warn => "WARN",
            CheckStatus::Fail => "FAIL",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Check {
    pub name: String,
    pub status: CheckStatus,
    pub detail: String,
}

#[derive(Debug, Clone)]
pub struct Report {
    pub version: String,
    pub checks: Vec<Check>,
}

impl Report {
    pub fn has_failures(&self) -> bool {
        self.checks.iter().any(|c| c.status == CheckStatus::Fail)
    }
}

pub fn run(version: &str, studio_process_name: &str) -> Report {
    let mut checks = Vec::new();

    match std::env::current_exe() {
        Ok(exe) => checks.push(Check {
            name: "Gojo binary".into(),
            status: CheckStatus::Ok,
            detail: format!("{} (v{version})", exe.display()),
        }),
        Err(e) => checks.push(Check {
            name: "Gojo binary".into(),
            status: CheckStatus::Warn,
            detail: e.to_string(),
        }),
    }

    let mut bat_ok = false;
    match mcp::mcp_bat_path() {
        None => checks.push(Check {
            name: "Roblox mcp.bat".into(),
            status: CheckStatus::Fail,
            detail: "LOCALAPPDATA is not set".into(),
        }),
        Some(bat) if !bat.exists() => checks.push(Check {
            name: "Roblox mcp.bat".into(),
            status: CheckStatus::Fail,
            detail: format!("missing at {}", bat.display()),
        }),
        Some(bat) => {
            bat_ok = true;
            checks.push(Check {
                name: "Roblox mcp.bat".into(),
                status: CheckStatus::Ok,
                detail: bat.display().to_string(),
            });
        }
    }

    if platform::is_process_running(studio_process_name) {
        checks.push(Check {
            name: "Roblox Studio process".into(),
            status: CheckStatus::Ok,
            detail: format!("{studio_process_name} is running"),
        });
    } else {
        checks.push(Check {
            name: "Roblox Studio process".into(),
            status: CheckStatus::Warn,
            detail: format!("{studio_process_name} is not running"),
        });
    }

    if bat_ok {
        match McpProcess::start() {
            Err(e) => checks.push(Check {
                name: "MCP handshake".into(),
                status: CheckStatus::Fail,
                detail: e,
            }),
            Ok(proc) => {
                if let Err(e) = proc.initialize() {
                    checks.push(Check {
                        name: "MCP handshake".into(),
                        status: CheckStatus::Fail,
                        detail: e,
                    });
                } else {
                    let tool_note = match proc.list_tools() {
                        Ok(native) => {
                            format!("initialized ({} native Roblox tools + 8 Gojo tools)", native.len())
                        }
                        Err(_) => "initialized".into(),
                    };
                    checks.push(Check {
                        name: "MCP handshake".into(),
                        status: CheckStatus::Ok,
                        detail: tool_note,
                    });

                    match studio::list_studios(&proc) {
                        Err(e) => checks.push(Check {
                            name: "Connected Studios".into(),
                            status: CheckStatus::Warn,
                            detail: e,
                        }),
                        Ok(studios) if studios.is_empty() => checks.push(Check {
                            name: "Connected Studios".into(),
                            status: CheckStatus::Warn,
                            detail: "0 connected Studios (open a place in Roblox Studio)".into(),
                        }),
                        Ok(studios) => {
                            let names: Vec<String> = studios
                                .iter()
                                .map(|s| format!("{} [{}]", s.name, s.id))
                                .collect();
                            checks.push(Check {
                                name: "Connected Studios".into(),
                                status: CheckStatus::Ok,
                                detail: format!("{} connected: {}", studios.len(), names.join(", ")),
                            });
                        }
                    }
                }
                proc.close();
            }
        }
    }

    if let Some(log_path) = platform::log_file_path() {
        match fs::metadata(&log_path) {
            Ok(meta) => checks.push(Check {
                name: "Gojo log file".into(),
                status: CheckStatus::Ok,
                detail: format!("{} ({} bytes)", log_path.display(), meta.len()),
            }),
            Err(_) => checks.push(Check {
                name: "Gojo log file".into(),
                status: CheckStatus::Ok,
                detail: format!("{} (will be created on first run)", log_path.display()),
            }),
        }
    }

    let clients = setup::default_clients();
    let mut configured = 0usize;
    let mut detected = 0usize;
    let mut summary = Vec::new();
    for c in &clients {
        if c.configured {
            configured += 1;
            detected += 1;
            summary.push(format!("{} (configured)", c.name));
        } else if c.exists || c.dir_exists {
            detected += 1;
            summary.push(format!("{} (not configured)", c.name));
        }
    }
    if detected == 0 {
        checks.push(Check {
            name: "MCP clients".into(),
            status: CheckStatus::Warn,
            detail: "no known MCP client configs found; run `gojo --setup all`".into(),
        });
    } else if configured == 0 {
        checks.push(Check {
            name: "MCP clients".into(),
            status: CheckStatus::Warn,
            detail: format!("{} — run `gojo --setup` to register Gojo", summary.join(", ")),
        });
    } else {
        checks.push(Check {
            name: "MCP clients".into(),
            status: CheckStatus::Ok,
            detail: summary.join(", "),
        });
    }

    let updater = UpdaterClient::new(version);
    match updater.check(version) {
        Err(e) => checks.push(Check {
            name: "GitHub updates".into(),
            status: CheckStatus::Warn,
            detail: format!("check failed: {e}"),
        }),
        Ok(u) if u.update_available => checks.push(Check {
            name: "GitHub updates".into(),
            status: CheckStatus::Warn,
            detail: format!(
                "v{} available (current v{}) — run `gojo --update`",
                u.latest_version, u.current_version
            ),
        }),
        Ok(u) => checks.push(Check {
            name: "GitHub updates".into(),
            status: CheckStatus::Ok,
            detail: format!("up to date (v{})", u.current_version),
        }),
    }

    Report {
        version: version.into(),
        checks,
    }
}

pub fn format_report(report: &Report) -> String {
    let mut b = format!("Gojo Doctor (v{})\n", report.version);
    for c in &report.checks {
        b.push_str(&format!(
            "  [{:<4}] {:<22} {}\n",
            c.status.as_str(),
            format!("{}:", c.name),
            c.detail
        ));
    }
    b.trim_end_matches('\n').to_string()
}
