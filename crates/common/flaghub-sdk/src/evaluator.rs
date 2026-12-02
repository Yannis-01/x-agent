mod targeting;

use crate::{
    attribute_registry::USER_ID,
    attribute_store::Values,
    hash_bucket,
    model::{
        EvalContext, ExperimentEntity, FeatureDefinition, FeatureRule, RuleKind, SavedGroupEntry,
        TargetingRuleRef,
    },
};
use serde_json::Value;
use std::{borrow::Cow, collections::HashMap};
use targeting::{Targeting, present, text};

pub(crate) use targeting::SavedGroup;
pub use targeting::{
    match_condition, match_conditions, match_saved_group, match_saved_group_targeting,
    targeting_matches,
};

/// Where an evaluation result came from (detailed design §3.1).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EvalSource {
    /// The feature's default value; no rule matched.
    DefaultValue,
    /// A force rule matched.
    Force,
    /// A rollout rule matched inside its hash range.
    Rollout,
    /// An experiment allocated a variation.
    Experiment,
    /// The feature is unknown; `value` is empty.
    NotFound,
}

/// One evaluation result before decoding (detailed design §3.1).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvalResult {
    /// Serialized value; empty when the source is `NotFound`.
    pub value: String,
    /// Declared value type of the feature.
    pub value_type: String,
    /// Which rule produced the value.
    pub source: EvalSource,
    /// Variation key for experiment results.
    pub variation_key: Option<String>,
    /// Experiment identifier for experiment results.
    pub experiment_id: Option<i64>,
}

impl EvalResult {
    /// Decode `value` by `value_type` (detailed design §10.4); `None` when unknown or unparsable.
    pub fn decoded_value(&self) -> Option<Value> {
        if self.source == EvalSource::NotFound {
            return None;
        }
        match self.value_type.as_str() {
            "boolean" => Some(Value::from(self.value == "true")),
            "number" => {
                let text = self.value.trim();
                if let Ok(integer) = text.parse::<i64>() {
                    return Some(Value::from(integer));
                }
                if let Ok(integer) = text.parse::<u64>() {
                    return Some(Value::from(integer));
                }
                serde_json::Number::from_f64(targeting::number(text)?).map(Value::Number)
            }
            "json" => serde_json::from_str(&self.value).ok(),
            _ => Some(Value::from(self.value.as_str())),
        }
    }

    pub(crate) fn found(value: &str, value_type: &str, source: EvalSource) -> Self {
        Self {
            value: value.into(),
            value_type: value_type.into(),
            source,
            variation_key: None,
            experiment_id: None,
        }
    }
}

/// Evaluate a typed definition with the same rules used for a cached snapshot.
pub fn evaluate_feature(
    feature: &FeatureDefinition,
    context: &EvalContext,
    experiments: Option<&HashMap<i64, ExperimentEntity>>,
    saved_groups: Option<&HashMap<i64, SavedGroupEntry>>,
) -> EvalResult {
    let mut attributes = context.attributes.clone();
    if !context.user_id.is_empty() {
        attributes.insert(USER_ID.into(), Value::from(context.user_id.as_str()));
    }
    let experiments = experiments
        .into_iter()
        .flatten()
        .map(|(id, experiment)| (*id, Experiment::from(experiment.clone())))
        .collect();
    let groups = saved_groups
        .into_iter()
        .flatten()
        .filter_map(|(id, group)| Some((*id, SavedGroup::new(group)?)))
        .collect();
    evaluate(
        "",
        &Feature::from(feature.clone()),
        &attributes,
        &experiments,
        &groups,
    )
}

pub(crate) struct Feature {
    default_value: String,
    value_type: String,
    key_name: Option<String>,
    rules: Vec<Rule>,
}

impl From<FeatureDefinition> for Feature {
    fn from(feature: FeatureDefinition) -> Self {
        Self {
            default_value: feature.default_value,
            value_type: feature.value_type,
            key_name: feature.key_name,
            rules: feature.rules.into_iter().map(Rule::from).collect(),
        }
    }
}

struct Rule {
    input: FeatureRule,
    targeting: Targeting,
}

impl From<FeatureRule> for Rule {
    fn from(input: FeatureRule) -> Self {
        let targeting = Targeting::from(TargetingRuleRef {
            conditions: input.conditions.as_deref(),
            conditions_match_type: input.conditions_match_type,
            saved_groups: input.saved_groups.as_deref(),
        });
        Self { input, targeting }
    }
}

pub(crate) struct Experiment {
    input: ExperimentEntity,
    targeting: Targeting,
}

impl From<ExperimentEntity> for Experiment {
    fn from(input: ExperimentEntity) -> Self {
        let targeting = Targeting::from(TargetingRuleRef {
            conditions: input.conditions.as_deref(),
            conditions_match_type: input.conditions_match_type,
            saved_groups: input.saved_groups.as_deref(),
        });
        Self { input, targeting }
    }
}

pub(crate) fn evaluate(
    key: &str,
    feature: &Feature,
    attributes: &Values,
    experiments: &HashMap<i64, Experiment>,
    groups: &HashMap<i64, SavedGroup>,
) -> EvalResult {
    let seed = nonempty(&feature.key_name).unwrap_or(key);
    feature
        .rules
        .iter()
        .filter(|rule| rule.input.enabled)
        .find_map(|rule| {
            let input = &rule.input;
            if input.kind == RuleKind::Experiment {
                let experiment = experiments.get(&input.experiment_id?)?;
                return evaluate_experiment(
                    experiment,
                    seed,
                    &feature.value_type,
                    attributes,
                    groups,
                );
            }
            if !rule.targeting.matches(attributes, groups) {
                return None;
            }
            let value = input.value.as_ref()?;
            let source = match input.kind {
                RuleKind::Force => EvalSource::Force,
                RuleKind::Rollout => {
                    let attribute = hash_attribute(attributes, &input.hash_attribute)?;
                    let bucket = hash_bucket(
                        nonempty(&input.seed).unwrap_or(seed),
                        &attribute,
                        input.hash_version,
                    );
                    if bucket >= input.coverage.unwrap_or(1.0_f64) {
                        return None;
                    }
                    EvalSource::Rollout
                }
                // Experiment rules always return above; treat a stray one as a skipped rule.
                RuleKind::Experiment => return None,
            };
            Some(EvalResult::found(value, &feature.value_type, source))
        })
        .unwrap_or_else(|| {
            EvalResult::found(
                &feature.default_value,
                &feature.value_type,
                EvalSource::DefaultValue,
            )
        })
}

fn evaluate_experiment(
    experiment: &Experiment,
    fallback_seed: &str,
    fallback_type: &str,
    attributes: &Values,
    groups: &HashMap<i64, SavedGroup>,
) -> Option<EvalResult> {
    let input = &experiment.input;
    if input.status != "running" || !experiment.targeting.matches(attributes, groups) {
        return None;
    }
    let attribute = hash_attribute(attributes, &input.hash_attribute)?;
    let seed = if input.key.is_empty() {
        fallback_seed
    } else {
        &input.key
    };
    let bucket = hash_bucket(seed, &attribute, None);
    let coverage = input.coverage.unwrap_or(1.0_f64);
    if bucket >= coverage {
        return None;
    }
    let total: f64 = input
        .variations
        .iter()
        .map(|variation| variation.weight.max(0.0))
        .sum();
    if total <= 0.0_f64 {
        return None;
    }

    let mut cumulative = 0.0_f64;
    let variation = input
        .variations
        .iter()
        .filter(|variation| variation.weight > 0.0_f64)
        .find(|variation| {
            cumulative += variation.weight / total;
            bucket < coverage * cumulative
        })
        .or_else(|| input.variations.last())?;
    let value_type = nonempty(&input.value_type).unwrap_or(fallback_type);
    let mut evaluation = EvalResult::found(&variation.value, value_type, EvalSource::Experiment);
    evaluation.variation_key = Some(variation.key.clone());
    evaluation.experiment_id = Some(input.id);
    Some(evaluation)
}

fn hash_attribute<'a>(attributes: &'a Values, attribute: &Option<String>) -> Option<Cow<'a, str>> {
    let value = attributes.get(nonempty(attribute).unwrap_or(USER_ID))?;
    present(value).then(|| text(value))
}

fn nonempty(value: &Option<String>) -> Option<&str> {
    value.as_deref().filter(|text| !text.is_empty())
}
