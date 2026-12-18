use std::{fmt::Debug, str::FromStr};

use evalexpr::{
    build_operator_tree, ContextWithMutableVariables, DefaultNumericTypes, EvalexprError,
    HashMapContext, Node, Value,
};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

pub use robotica_common::robotica::amber::rules::Context;
use robotica_common::robotica::amber::rules::{Rule as CommonRule, RuleSet as CommonRuleSet};

/// A compiled evalexpr condition.
#[derive(Clone)]
pub struct Condition {
    source: String,
    node: Node,
}

#[allow(clippy::use_self, clippy::missing_fields_in_debug)]
impl Debug for Condition {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Condition")
            .field("source", &self.source)
            .finish()
    }
}

impl PartialEq for Condition {
    fn eq(&self, other: &Self) -> bool {
        self.source == other.source
    }
}

impl Serialize for Condition {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.source)
    }
}

impl FromStr for Condition {
    type Err = EvalexprError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        build_operator_tree::<DefaultNumericTypes>(s).map(|node| Self {
            source: s.to_string(),
            node,
        })
    }
}

impl<'de> Deserialize<'de> for Condition {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let source: String = Deserialize::deserialize(deserializer)?;
        build_operator_tree::<DefaultNumericTypes>(&source)
            .map(|node| Self { source, node })
            .map_err(|e| serde::de::Error::custom(format!("Error parsing condition: {e}")))
    }
}

#[derive(Serialize, Deserialize)]
pub struct Rule<T> {
    condition: Condition,
    result: T,
}

impl<T: Clone> Clone for Rule<T> {
    fn clone(&self) -> Self {
        Self {
            condition: self.condition.clone(),
            result: self.result.clone(),
        }
    }
}

impl<T: Debug> Debug for Rule<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rule")
            .field("condition", &self.condition)
            .field("result", &self.result)
            .finish()
    }
}
impl<T: PartialEq> PartialEq for Rule<T> {
    fn eq(&self, other: &Self) -> bool {
        self.condition == other.condition && self.result == other.result
    }
}

impl<T> Rule<T> {
    #[cfg(test)]
    pub const fn new(condition: Condition, result: T) -> Self {
        Self { condition, result }
    }
}

#[derive(Serialize, Deserialize)]
pub struct RuleSet<T> {
    rules: Vec<Rule<T>>,
}

impl<T: Clone> Clone for RuleSet<T> {
    fn clone(&self) -> Self {
        Self {
            rules: self.rules.clone(),
        }
    }
}

impl<T: Debug> Debug for RuleSet<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RuleSet")
            .field("rules", &self.rules)
            .finish()
    }
}

impl<T: PartialEq> PartialEq for RuleSet<T> {
    fn eq(&self, other: &Self) -> bool {
        self.rules == other.rules
    }
}

impl<T> RuleSet<T> {
    pub const fn new(rules: Vec<Rule<T>>) -> Self {
        Self { rules }
    }

    pub fn apply(&self, context: &Context) -> Option<&T> {
        let ctx = to_evalexpr_context(context);
        self.rules
            .iter()
            .find(|rule| {
                rule.condition
                    .node
                    .eval_boolean_with_context(&ctx)
                    .unwrap_or_else(|e| {
                        tracing::error!("Error evaluating rule: {:?}", e);
                        false
                    })
            })
            .map(|rule| &rule.result)
    }

    /// Get the rules in their shared, unparsed representation used on the
    /// wire (conditions as source strings).
    pub fn to_common(&self) -> CommonRuleSet<T>
    where
        T: Clone,
    {
        CommonRuleSet::new(
            self.rules
                .iter()
                .map(|rule| CommonRule::new(rule.condition.source.clone(), rule.result.clone()))
                .collect(),
        )
    }
}

fn to_evalexpr_context(context: &Context) -> HashMapContext<DefaultNumericTypes> {
    let mut ctx = HashMapContext::new();
    ctx.set_value(
        "days_since_epoch".into(),
        Value::Int(i64::from(context.get_days_since_epoch())),
    )
    .ok();
    ctx.set_value(
        "day_of_week".into(),
        Value::String(context.get_day_of_week().to_string()),
    )
    .ok();
    ctx.set_value("hour".into(), Value::Int(i64::from(context.get_hour())))
        .ok();
    ctx.set_value(
        "current_price".into(),
        Value::Float(f64::from(context.get_current_price())),
    )
    .ok();
    ctx.set_value(
        "weighted_price".into(),
        Value::Float(f64::from(context.get_weighted_price())),
    )
    .ok();
    ctx.set_value("is_on".into(), Value::Boolean(context.get_is_on()))
        .ok();
    ctx
}
