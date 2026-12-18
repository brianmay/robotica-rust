//! A plan with user data

use std::fmt::Debug;

use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use tracing::info;

use super::plan::{get_cheapest, Plan};
use super::price::GeneralPrices;
use crate::robotica::entities::Id;

/// A plan with user data
#[derive(Serialize, Deserialize, Debug, PartialEq, Clone)]
pub struct UserPlan<R> {
    plan: Plan,
    request: R,
    cost: f32,
}

impl<R> UserPlan<R> {
    /// Get the cheapest plan for the given request.
    fn get_cheapest(
        id: &Id,
        kw: f32,
        start_search: DateTime<Utc>,
        end_search: DateTime<Utc>,
        required_duration: TimeDelta,
        prices: &GeneralPrices,
        request: R,
    ) -> Option<Self> {
        let plan = get_cheapest(id, kw, start_search, end_search, required_duration, prices);
        plan.map(|(plan, cost)| Self {
            plan,
            request,
            cost,
        })
    }

    /// Get a copy of the plan with the start time replaced.
    #[must_use]
    pub fn with_start_time(self, start_time: DateTime<Utc>) -> Self {
        Self {
            plan: self.plan.with_start_time(start_time),
            request: self.request,
            cost: self.cost,
        }
    }

    /// Get the start time of the plan
    #[must_use]
    pub const fn get_start_time(&self) -> DateTime<Utc> {
        self.plan.get_start_time()
    }

    /// Get the end time of the plan
    #[must_use]
    pub const fn get_end_time(&self) -> DateTime<Utc> {
        self.plan.get_end_time()
    }

    /// Get the time delta of the plan
    #[must_use]
    pub fn get_timedelta(&self) -> TimeDelta {
        self.plan.get_timedelta()
    }

    /// Get the time left in the plan
    #[must_use]
    pub fn get_time_left(&self, now: DateTime<Utc>) -> TimeDelta {
        self.plan.get_time_left(now)
    }

    /// Check if the plan is current
    #[must_use]
    pub fn is_current(&self, now: DateTime<Utc>) -> bool {
        self.plan.is_current(now)
    }

    /// Get the forecast cost of running the plan from `now`.
    ///
    /// Returns [`None`] when the plan has already expired or the price data
    /// does not cover the whole plan.
    #[must_use]
    pub fn get_forecast_cost(
        &self,
        id: &Id,
        now: DateTime<Utc>,
        prices: &GeneralPrices,
    ) -> Option<f32> {
        self.plan.get_forecast_cost(id, now, prices)
    }

    /// Get the forecast average cost of the plan per hour from `now`.
    #[must_use]
    pub fn get_forecast_average_cost(
        &self,
        id: &Id,
        now: DateTime<Utc>,
        prices: &GeneralPrices,
    ) -> Option<f32> {
        let duration = self.plan.get_timedelta();
        #[allow(clippy::cast_precision_loss)]
        let duration = duration.num_seconds() as f32 / 3600.0;
        self.plan
            .get_forecast_cost(id, now, prices)
            .map(|cost| cost / duration)
    }

    /// Get average cost of the plan per hour
    #[must_use]
    pub fn get_average_cost_per_hour(&self) -> f32 {
        let duration = self.plan.get_timedelta();
        #[allow(clippy::cast_precision_loss)]
        let duration = duration.num_seconds() as f32 / 3600.0;
        self.cost / duration
    }

    /// Get the total cost of the plan
    #[must_use]
    pub const fn get_total_cost(&self) -> f32 {
        self.cost
    }

    /// Get the kw of the plan
    #[must_use]
    pub const fn get_kw(&self) -> f32 {
        self.plan.get_kw()
    }

    /// Get the request of the plan
    #[must_use]
    pub const fn get_request(&self) -> &R {
        &self.request
    }
}

/// An optional plan with user data
#[allow(clippy::module_name_repetitions)]
#[derive(Serialize, Deserialize, Debug, PartialEq, Clone)]
pub struct MaybeUserPlan<R>(Option<UserPlan<R>>);

impl<R> MaybeUserPlan<R> {
    /// Create a new empty plan
    #[must_use]
    pub const fn new_none() -> Self {
        Self(None)
    }

    /// Get the cheapest plan for the given request, or an empty plan when
    /// no plan can be constructed.
    #[must_use]
    pub fn get_cheapest(
        id: &Id,
        kw: f32,
        start_search: DateTime<Utc>,
        end_search: DateTime<Utc>,
        required_duration: TimeDelta,
        prices: &GeneralPrices,
        request: R,
    ) -> Self {
        let maybe_plan = UserPlan::get_cheapest(
            id,
            kw,
            start_search,
            end_search,
            required_duration,
            prices,
            request,
        );
        Self(maybe_plan)
    }

    /// Get the plan
    #[must_use]
    pub const fn get(&self) -> Option<&UserPlan<R>> {
        self.0.as_ref()
    }

    /// Test helper: create a plan with no cost.
    #[must_use]
    pub const fn new_test(
        kw: f32,
        start_time: DateTime<Utc>,
        end_time: DateTime<Utc>,
        request: R,
    ) -> Self {
        let user_plan = UserPlan {
            plan: Plan::new_test(kw, start_time, end_time),
            request,
            cost: 0.0,
        };
        Self(Some(user_plan))
    }

    /// Test helper: get the underlying plan.
    #[must_use]
    pub const fn get_plan(&self) -> Option<&Plan> {
        if let Some(user_plan) = &self.0 {
            Some(&user_plan.plan)
        } else {
            None
        }
    }

    /// Get the average cost of the plan per hour
    #[must_use]
    pub fn get_average_cost_per_hour(&self) -> Option<f32> {
        self.0.as_ref().map(UserPlan::get_average_cost_per_hour)
    }

    /// Get the total cost of the plan
    #[must_use]
    pub fn get_total_cost(&self) -> Option<f32> {
        self.0.as_ref().map(UserPlan::get_total_cost)
    }
}

impl<T: Copy + Debug + PartialEq> MaybeUserPlan<T> {
    /// Update the plan, choosing between the old plan (`self`) and a newly
    /// generated plan.
    ///
    /// The new plan is used unless:
    ///
    /// * the device is currently running (`is_on`) on the old plan, the new
    ///   plan hasn't started yet, and the new plan isn't sufficiently cheaper
    ///   to justify switching; or
    /// * there is no new plan and the current cost hasn't risen above 80%
    ///   of the old plan's cost (in which case the old plan is kept).
    ///
    /// The new plan is always forced when the request has changed, when
    /// either plan has no valid cost, or when the device is not running.
    #[must_use]
    #[allow(clippy::cognitive_complexity)]
    pub fn update_plan(
        self,
        id: &Id,
        prices: &GeneralPrices,
        now: DateTime<Utc>,
        maybe_new_user_plan: Self,
        is_on: bool,
    ) -> Self {
        let old_user_plan = self;

        let Some(old_user_plan) = old_user_plan.0 else {
            info!(%id, plan = ?maybe_new_user_plan, "No old plan available, using new Plan");
            return maybe_new_user_plan;
        };

        let Some(old_average_cost) = old_user_plan.get_forecast_average_cost(id, now, prices)
        else {
            info!(%id, plan = ?maybe_new_user_plan, "Old plan available but cannot get cost; using new plan");
            return maybe_new_user_plan;
        };

        let Some(new_user_plan) = maybe_new_user_plan.0 else {
            // No new plan.
            // This has to be a special case; we can't use a nil plan because a nil plan has no average cost.
            let old_average_cost = old_user_plan.get_average_cost_per_hour();
            let new_current_cost = old_user_plan.get_forecast_average_cost(id, now, prices);
            let discard_plan = new_current_cost
                .is_none_or(|new_average_cost| old_average_cost > new_average_cost * 0.8);

            let result = if discard_plan {
                info!(%id, old_average_cost, new_current_cost, plan = ?old_user_plan, "No new plan available; price rise too much; discarding plan");
                Self(None)
            } else {
                info!(%id, old_average_cost, new_current_cost, plan = ?old_user_plan, "No new plan available; keeping old plan");
                Self(Some(old_user_plan))
            };
            return result;
        };

        let new_average_cost = new_user_plan.get_average_cost_per_hour();

        // If there is more then 30 minutes left on old plan
        // and new plan is cheaper then 80% of old plan, then force new plan.
        // Or if the charge limit has changed, force new plan.
        //
        // If either of the costs is NaN this means the period had no time,
        // so we should force the new plan.
        let time_left = old_user_plan.get_time_left(now);
        let absolute_savings = old_average_cost - new_average_cost;
        let threshold_reached = new_average_cost.is_nan()
            || old_average_cost.is_nan()
            || (new_average_cost < old_average_cost * 0.8
                && absolute_savings > 1.0
                && time_left >= TimeDelta::minutes(30));
        let has_changed = old_user_plan.request != new_user_plan.request;
        let force = threshold_reached || has_changed;

        let old_plan_is_on = old_user_plan.is_current(now);
        let new_plan_is_on = new_user_plan.is_current(now);

        // When not on, always prefer the new plan so we have a plan ready
        // for when the device turns on. Cost doesn't matter in this case.
        if !is_on {
            info!(
                %id,
                ?old_user_plan,
                old_plan_is_on,
                ?new_user_plan,
                new_plan_is_on,
                is_on,
                plan=?new_user_plan,
                "Not charging; choosing new plan"
            );
            return Self(Some(new_user_plan));
        }

        // If new plan continues old plan, use the old start time.
        let new_user_plan = if old_plan_is_on && new_plan_is_on {
            new_user_plan.with_start_time(old_user_plan.get_start_time())
        } else {
            new_user_plan
        };

        #[allow(clippy::match_same_arms)]
        let use_new_plan = match (old_plan_is_on, new_plan_is_on, force) {
            // force criteria met, use new plan
            (_, _, true) => true,

            // Turning off but not meeting threshold, don't change
            (true, false, false) => false,

            // Already off, use new plan
            (false, _, false) => true,

            // Already on and staying on, use new plan
            (true, true, false) => true,
        };

        if use_new_plan {
            info!(
                %id,
                ?old_user_plan,
                old_average_cost,
                old_plan_is_on,
                ?new_user_plan,
                new_average_cost = new_user_plan.get_average_cost_per_hour(),
                new_plan_is_on,
                threshold_reached,
                has_changed,
                force,
                plan=?new_user_plan,
                "Choosing new plan"
            );
            Self(Some(new_user_plan))
        } else {
            info!(
                %id,
                ?old_user_plan,
                old_average_cost,
                old_plan_is_on,
                ?new_user_plan,
                new_average_cost = new_user_plan.get_average_cost_per_hour(),
                new_plan_is_on,
                threshold_reached,
                has_changed,
                force,
                plan=?old_user_plan,
                "Choosing old plan"
            );
            Self(Some(old_user_plan))
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    #![allow(clippy::bool_assert_comparison)]

    use chrono::FixedOffset;
    use float_cmp::assert_approx_eq;
    use std::time::Duration;

    use crate::robotica::amber::price::{
        ChannelType, Descriptor, IntervalType, PeriodType, PriceResponse, TariffInformation,
    };

    use super::*;

    const INTERVAL: Duration = crate::datetime::duration::minutes(30);

    fn dt(dt: impl Into<String>) -> DateTime<Utc> {
        dt.into().parse().unwrap()
    }

    #[derive(Copy, Clone, Debug, PartialEq)]
    struct Request {}

    #[rstest::rstest]
    #[case(
        dt("2020-01-01T00:00:00Z"),
        dt("2020-01-01T05:30:00Z"),
        TimeDelta::minutes(120),
        dt("2020-01-01T02:00:00Z"),
        dt("2020-01-01T04:00:00Z"),
        307.19995
    )]
    fn test_update_charge_plan(
        #[case] start_time: DateTime<Utc>,
        #[case] end_time: DateTime<Utc>,
        #[case] required_duration: TimeDelta,
        #[case] expected_start_time: DateTime<Utc>,
        #[case] expected_end_time: DateTime<Utc>,
        #[case] expected_cost: f32,
    ) {
        let timezone = FixedOffset::east_opt(11 * 60 * 60).unwrap();
        let id = Id::new("test").unwrap();

        let pr = |start_time: DateTime<Utc>, price, interval_type| {
            let date = start_time.with_timezone(&timezone).date_naive();
            let end_time = start_time + INTERVAL;
            PriceResponse {
                date,
                start_time,
                end_time,
                per_kwh: price,
                spot_per_kwh: price,
                interval_type,
                renewables: 0.0,
                duration: 0,
                channel_type: ChannelType::General,
                nem_time: start_time,
                descriptor: Descriptor::Neutral,
                estimate: Some(false),
                spike_status: "None".to_string(),
                advanced_price: None,
                tariff_information: Some(TariffInformation {
                    period: PeriodType::Peak,
                    season: None,
                    block: None,
                    demand_window: None,
                }),
            }
        };

        let prices = vec![
            pr(
                dt("2020-01-01T00:00:00Z"),
                30.0,
                IntervalType::ActualInterval,
            ),
            pr(
                dt("2020-01-01T00:30:00Z"),
                30.0,
                IntervalType::ActualInterval,
            ),
            pr(
                dt("2020-01-01T01:00:00Z"),
                30.0,
                IntervalType::CurrentInterval,
            ),
            pr(
                dt("2020-01-01T01:30:00Z"),
                30.0,
                IntervalType::ForecastInterval,
            ),
            pr(
                dt("2020-01-01T02:00:00Z"),
                20.0,
                IntervalType::ForecastInterval,
            ),
            pr(
                dt("2020-01-01T02:30:00Z"),
                20.0,
                IntervalType::ForecastInterval,
            ),
            pr(
                dt("2020-01-01T03:00:00Z"),
                20.0,
                IntervalType::ForecastInterval,
            ),
            pr(
                dt("2020-01-01T03:30:00Z"),
                20.0,
                IntervalType::ForecastInterval,
            ),
            pr(
                dt("2020-01-01T04:00:00Z"),
                30.0,
                IntervalType::ForecastInterval,
            ),
            pr(
                dt("2020-01-01T04:30:00Z"),
                30.0,
                IntervalType::ForecastInterval,
            ),
            pr(
                dt("2020-01-01T05:00:00Z"),
                30.0,
                IntervalType::ForecastInterval,
            ),
        ];

        let prices = GeneralPrices {
            list: &prices,
            interval: INTERVAL,
        };

        let maybe_new_plan = MaybeUserPlan::get_cheapest(
            &id,
            7.68,
            start_time,
            end_time,
            required_duration,
            &prices,
            Request {},
        );
        let user_plan = MaybeUserPlan::new_none();
        let user_plan = user_plan.update_plan(&id, &prices, start_time, maybe_new_plan, false);

        let plan = user_plan.0.unwrap();
        let cost = plan.get_forecast_cost(&id, start_time, &prices).unwrap();
        assert_approx_eq!(f32, plan.get_kw(), 7.680);
        assert_eq!(plan.get_start_time(), expected_start_time);
        assert_eq!(plan.get_end_time(), expected_end_time);
        assert_approx_eq!(f32, cost, expected_cost);
    }
}
