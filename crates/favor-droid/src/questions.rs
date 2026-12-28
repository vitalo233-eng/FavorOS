//! Questions of Android (permissions, installs, "Share") in windows of the desktop.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use crate::access;
use crate::config::UserPaths;

/// More windows than a person opens; a program that asks without an end is refused.
const MAX_WINDOWS: usize = 8;

struct Window {
    child: Child,
    /// Lines for the window. Another thread writes them: a window that hangs stops only itself.
    input: Sender<String>,
    /// Who waits for the answer. A new question takes the place of the one before it.
    waiting: Arc<Mutex<Option<Sender<Value>>>>,
}

impl Drop for Window {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Default)]
pub struct Questions {
    windows: Mutex<HashMap<String, Window>>,
}

fn refused() -> Value {
    json!({ "answer": "", "choice": "" })
}

/// A description that only shows something (`busy`) does not wait for an answer.
fn wants_answer(spec: &Value) -> bool {
    ["buttons", "targets"].iter().any(|k| spec[*k].as_array().is_some_and(|a| !a.is_empty()))
}

impl Questions {
    pub fn ask(&self, paths: &UserPaths, id: &str, spec: &Value) -> Result<Value, String> {
        let line = format!("{spec}\n");
        let (to, answer) = channel();
        {
            let mut windows = self.windows.lock().unwrap_or_else(|e| e.into_inner());
            windows.retain(|_, w| matches!(w.child.try_wait(), Ok(None)));
            let written = windows.get_mut(id).is_some_and(|w| {
                *w.waiting.lock().unwrap_or_else(|e| e.into_inner()) = Some(to.clone());
                w.input.send(line.clone()).is_ok()
            });
            if !written {
                windows.remove(id);
                if windows.len() >= MAX_WINDOWS {
                    return Err("too many questions".into());
                }
                let program = access::user_command(paths, "/usr/bin/favor-pkg");
                windows.insert(id.to_string(), open(program, line, to)?);
            }
        }
        if !wants_answer(spec) {
            return Ok(refused());
        }
        // Closed, killed or replaced by a new question: nobody answers.
        Ok(answer.recv().unwrap_or_else(|_| refused()))
    }

    pub fn close(&self, id: &str) {
        self.windows.lock().unwrap_or_else(|e| e.into_inner()).remove(id);
    }
}

fn open(mut program: Command, line: String, to: Sender<Value>) -> Result<Window, String> {
    let mut child = program
        .arg("--ask")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("favor-pkg: {e}"))?;
    let (Some(mut pipe), Some(output)) = (child.stdin.take(), child.stdout.take()) else {
        return Err("favor-pkg: no pipes".into());
    };
    let (input, lines) = channel::<String>();
    let _ = input.send(line);
    std::thread::spawn(move || {
        for line in lines {
            if pipe.write_all(line.as_bytes()).is_err() {
                return;
            }
        }
    });
    let waiting = Arc::new(Mutex::new(Some(to)));
    let slot = waiting.clone();
    std::thread::spawn(move || {
        for line in BufReader::new(output).lines().map_while(Result::ok) {
            let Ok(answer) = serde_json::from_str::<Value>(&line) else { continue };
            if let Some(to) = slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
                let _ = to.send(answer);
            }
        }
        slot.lock().unwrap_or_else(|e| e.into_inner()).take();
    });
    Ok(Window { child, input, waiting })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_questions_wait() {
        assert!(wants_answer(&json!({ "buttons": [{ "key": "ok" }] })));
        assert!(wants_answer(&json!({ "targets": [{ "key": "0" }], "buttons": [] })));
        assert!(!wants_answer(&json!({ "busy": true, "buttons": [] })));
    }

    #[test]
    fn a_window_that_hangs_stops_nobody() {
        let (to, answer) = channel();
        let mut shell = Command::new("sh");
        shell.args(["-c", "exec sleep 60"]);
        let window = open(shell, "x".repeat(1 << 20), to).unwrap();
        // More than a pipe holds, and nobody reads it.
        assert!(window.input.send("x".repeat(1 << 20)).is_ok());
        drop(window);
        assert!(answer.recv_timeout(std::time::Duration::from_secs(5)).is_err_and(|e| e == std::sync::mpsc::RecvTimeoutError::Disconnected));
    }
}
