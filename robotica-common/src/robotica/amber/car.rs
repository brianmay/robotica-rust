//! Shared amber car types
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde::Serialize;

use super::combined;

/// Set charge end time override
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct SetChargeEndTime {
    /// End time to charge by
    pub end_time: DateTime<Utc>,
    /// Minimum charge level
    pub min_charge: u8,
}

/// Charge request
#[derive(Copy, Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
#[serde(tag = "type", content = "value")]
#[serde(rename_all = "snake_case")]
pub enum ChargeRequest {
    /// Charge to a specific level
    ChargeTo(u8),
}

impl Default for ChargeRequest {
    fn default() -> Self {
        Self::ChargeTo(0)
    }
}

impl std::fmt::Display for ChargeRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ChargeRequest::ChargeTo(level) => write!(f, "charge to {level}%"),
        }
    }
}

/// Charge state
#[derive(Debug, Serialize, Deserialize, PartialEq, Clone)]
pub struct State {
    /// The current battery level
    pub battery_level: u8,

    /// The minimum charge level for tomorrow
    pub min_charge_tomorrow: u8,

    /// The combined state
    #[serde(flatten)]
    pub combined: combined::State<ChargeRequest>,

    /// Charge requirements
    pub charge_end_time: SetChargeEndTime,
}

impl State {
    /// Get the result of the charge request
    #[must_use]
    pub const fn get_result(&self) -> &ChargeRequest {
        self.combined.get_result()
    }
}
