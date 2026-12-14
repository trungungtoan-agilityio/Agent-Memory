//! Turns raw events into observations and history, and a session into a
//! summary. Phase 4 adds the Claude API implementation.

use crate::memory::history::{Item, ItemDraft};
use crate::memory::store::{Observation, ObservationDraft, Prompt, RawEvent, SummaryDraft};
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct ItemUpdate {
    pub id: i64,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub note: String,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
pub struct ObserveResult {
    #[serde(default)]
    pub observations: Vec<ObservationDraft>,
    /// New items; `feature` is filled in by the worker from the code map.
    #[serde(default)]
    pub items: Vec<ItemDraft>,
    #[serde(default)]
    pub updates: Vec<ItemUpdate>,
}

#[derive(Debug)]
pub enum CompressError {
    /// The model declined; retrying the same input will not help.
    Refused(String),
    Failed(String),
    /// Not now (daily limit): the events stay pending and are not counted as a failure.
    Later(String),
}

impl std::fmt::Display for CompressError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CompressError::Refused(m) => write!(f, "model declined: {m}"),
            CompressError::Failed(m) | CompressError::Later(m) => write!(f, "{m}"),
        }
    }
}

pub trait Compressor: Send + Sync {
    fn observe(
        &self,
        prompts: &[Prompt],
        events: &[RawEvent],
        open_items: &[Item],
    ) -> Result<ObserveResult, CompressError>;
    fn summarize(
        &self,
        prompts: &[Prompt],
        observations: &[Observation],
    ) -> Result<Option<SummaryDraft>, CompressError>;
    /// The same compressor with a repository's model and effort (#29); None: use this one.
    fn configured(&self, _model: &str, _effort: &str) -> Option<std::sync::Arc<dyn Compressor>> {
        None
    }
}
