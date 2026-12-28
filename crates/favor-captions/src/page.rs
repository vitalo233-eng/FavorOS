//! What the page in Settings and `favor-captions --bridge` tell each other.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Choices {
    /// 0 = find out by itself, then the languages of [`News::Hello`].
    pub language: usize,
    pub to_english: bool,
    pub letters: u8,
    pub density: u8,
    pub lines: u8,
    pub at_top: bool,
}

/// To the process.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Order {
    Turn(bool),
    Fetch(usize),
    /// Stops the fetching.
    Stop,
    Use(usize),
    Remove(usize),
    Choose(Choices),
    Save,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Model {
    pub size: String,
    pub present: bool,
    pub chosen: bool,
    /// -1 not being fetched, else 0..1.
    pub progress: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct View {
    pub engine: bool,
    pub ready: bool,
    pub running: bool,
    pub starting: bool,
    pub can_translate: bool,
    pub note: String,
    pub message: String,
    pub trouble: String,
    pub heard: String,
    pub models: Vec<Model>,
}

/// To the page. The choices are said once: later the page itself changes them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum News {
    Hello { licence: String, languages: Vec<String>, choices: Choices },
    View(View),
}
