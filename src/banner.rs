use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use crate::protocol::ToolCaller;
use crate::studio;

const WIDTH: usize = 56;

pub const ERR_NO_CONNECTED_STUDIO: &str = "no connected Studio instance";

pub fn print_with_target(caller: &dyn ToolCaller) -> Result<String, String> {
    let studios = studio::list_studios(caller)?;
    if studios.is_empty() {
        return Err(ERR_NO_CONNECTED_STUDIO.into());
    }
    let target = &studios[0];
    studio::execute_luau(caller, &target.id, "Edit", &banner_code(&target.name))?;
    Ok(target.name.clone())
}

pub fn print_with_target_retry(
    cancel: &AtomicBool,
    caller: &dyn ToolCaller,
    attempts: usize,
    interval: Duration,
) -> Result<String, String> {
    let attempts = attempts.max(1);
    let mut last_err = ERR_NO_CONNECTED_STUDIO.to_string();
    for attempt in 0..attempts {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        match print_with_target(caller) {
            Ok(place) => return Ok(place),
            Err(err) => {
                last_err = err.clone();
                if err != ERR_NO_CONNECTED_STUDIO || attempt + 1 == attempts {
                    return Err(err);
                }
                if !interval.is_zero() {
                    let step = Duration::from_millis(100);
                    let mut slept = Duration::ZERO;
                    while slept < interval {
                        if cancel.load(Ordering::Relaxed) {
                            return Err("cancelled".into());
                        }
                        let chunk = (interval - slept).min(step);
                        thread::sleep(chunk);
                        slept += chunk;
                    }
                }
            }
        }
    }
    Err(last_err)
}

pub fn banner_code(studio_name: &str) -> String {
    let clean = studio_name.replace(['\r', '\n'], " ");
    let rule = "━".repeat(WIDTH);
    let lines = [
        String::new(),
        rule.clone(),
        center("⚡ G O J O   M C P  //  O N L I N E ⚡", WIDTH),
        "   STATUS  :  ONLINE 🟢".to_string(),
        "   LINK    :  ROBLOX STUDIO 💻".to_string(),
        format!("   TARGET  :  {clean} 🏷️"),
        "   READY   :  TOOLS DISCOVERABLE 🔍".to_string(),
        rule,
    ];
    format!("print({})", studio::luau_quote(&lines.join("\n")))
}

fn center(value: &str, target_width: usize) -> String {
    let char_len = value.chars().count();
    if char_len >= target_width {
        return value.to_string();
    }
    format!("{}{}", " ".repeat((target_width - char_len) / 2), value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{text_result, ToolResult};
    use serde_json::{Map, Value};
    use std::sync::atomic::AtomicUsize;

    struct DelayedStudio {
        list_calls: AtomicUsize,
        exec_calls: AtomicUsize,
        ready_at: usize,
    }

    impl ToolCaller for DelayedStudio {
        fn call_tool(&self, name: &str, _: Map<String, Value>) -> Result<ToolResult, String> {
            match name {
                "list_roblox_studios" => {
                    let n = self.list_calls.fetch_add(1, Ordering::SeqCst) + 1;
                    if n < self.ready_at {
                        Ok(text_result(r#"{"studios":[]}"#, false))
                    } else {
                        Ok(text_result(
                            r#"{"studios":[{"id":"s1","name":"Sun City RP"}]}"#,
                            false,
                        ))
                    }
                }
                "execute_luau" => {
                    self.exec_calls.fetch_add(1, Ordering::SeqCst);
                    Ok(text_result("ok", false))
                }
                other => Err(format!("unexpected: {other}")),
            }
        }
    }

    #[test]
    fn code_layout_contains_banner_elements() {
        let out = banner_code("Sun City RP");
        assert!(out.contains("⚡ G O J O   M C P  //  O N L I N E ⚡"));
        assert!(out.contains("Sun City RP"));
        assert!(out.contains("TOOLS DISCOVERABLE"));
    }

    #[test]
    fn retry_waits_for_studio() {
        let caller = DelayedStudio {
            list_calls: AtomicUsize::new(0),
            exec_calls: AtomicUsize::new(0),
            ready_at: 3,
        };
        let cancel = AtomicBool::new(false);
        let place = print_with_target_retry(&cancel, &caller, 5, Duration::from_millis(1)).unwrap();
        assert_eq!(place, "Sun City RP");
        assert_eq!(caller.list_calls.load(Ordering::SeqCst), 3);
        assert_eq!(caller.exec_calls.load(Ordering::SeqCst), 1);
    }
}
