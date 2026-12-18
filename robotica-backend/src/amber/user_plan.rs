//! Tokio sleep helpers for [`MaybeUserPlan`].
//!
//! The [`MaybeUserPlan`] type itself lives in `robotica-common` so that the
//! backend (which produces and serialises it) and the frontend (which
//! deserialises it) share a single definition. These helpers stay in the
//! backend because they require tokio, which `robotica-common` (shared with
//! the WASM frontend) does not depend on.

use std::time::Duration;

use chrono::Utc;
use robotica_common::robotica::amber::user_plan::MaybeUserPlan;
use tokio::time::{sleep_until, Instant};

/// Async sleep helpers for [`MaybeUserPlan`].
pub trait SleepUntilPlan {
    /// Sleep until the plan start time.
    ///
    /// Returns [`None`] if there is no plan, or the start time is in the
    /// past (which is always the case while the plan is active).
    async fn sleep_until_plan_start(&self) -> Option<()>;

    /// Sleep until the plan end time.
    ///
    /// Returns [`None`] if there is no plan. If the end time is in the past
    /// this returns immediately; it is assumed the expired plan will be
    /// dropped.
    async fn sleep_until_plan_end(&self) -> Option<()>;
}

impl<T: Sync> SleepUntilPlan for MaybeUserPlan<T> {
    async fn sleep_until_plan_start(&self) -> Option<()> {
        // If duration is negative, we can't sleep because this happened in the past.
        // This will always happen while plan is active.
        // In this case we return None.
        let start_time = self
            .get()
            .and_then(|plan| (plan.get_start_time() - Utc::now()).to_std().ok());

        if let Some(start_time) = start_time {
            sleep_until(Instant::now() + start_time).await;
            Some(())
        } else {
            None
        }
    }

    async fn sleep_until_plan_end(&self) -> Option<()> {
        // If plan end time is in the past this will return immediately.
        // It is assumed the expired plan will be dropped.
        let end_time = self.get().map(|plan| {
            (plan.get_end_time() - Utc::now())
                .to_std()
                .unwrap_or_else(|_| Duration::from_secs(0))
        });

        if let Some(end_time) = end_time {
            sleep_until(Instant::now() + end_time).await;
            Some(())
        } else {
            None
        }
    }
}
