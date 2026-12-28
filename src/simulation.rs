//! Read-only execution and capability reports backed by the tagged evaluator.

mod bindings;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use m1_eval::{
    CanTransferDirection, CoverageReport, EvalError, Loaded, Scenario, SerialDirection, Trace,
    TriggerStatus,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub use crate::snapshot::ProjectSummary;
use crate::{limits, snapshot::Snapshot};

/// The scenario is always inline. Text is TOML, objects use the m1-eval JSON shape.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum ScenarioInput {
    Json(BTreeMap<String, Value>),
    Toml(String),
}

const SCENARIO_ERROR: &str = "invalid inline scenario. Check mode, target, duration_s, base_rate_hz, channel series and virtual I/O";
const TICK_SETTING: &str = "M1_MCP_MAX_SIMULATION_TICKS";

impl ScenarioInput {
    pub(crate) fn parse(&self) -> Result<Scenario, String> {
        let size_error = "inline scenario exceeds the 2 MiB per-request limit";
        let document: Value = match self {
            Self::Json(fields) => {
                let bytes = serde_json::to_vec(fields).map_err(|_| SCENARIO_ERROR)?;
                if bytes.len() as u64 > limits::MAX_REQUEST_SOURCE_BYTES {
                    return Err(size_error.into());
                }
                serde_json::from_slice(&bytes).map_err(|_| SCENARIO_ERROR)?
            }
            Self::Toml(text) => {
                if text.len() as u64 > limits::MAX_REQUEST_SOURCE_BYTES {
                    return Err(size_error.into());
                }
                toml::from_str(text).map_err(|_| SCENARIO_ERROR)?
            }
        };
        // v0.6.2 accepts unknown fields in these particular records. Reject
        // typos and unsupported extensions instead of silently losing stimuli.
        if document.get("simulation").is_some() {
            return Err("the pinned m1-eval release cannot model [simulation] settings".into());
        }
        validate_keys(
            &document,
            &[
                "mode",
                "target",
                "duration_s",
                "base_rate_hz",
                "inputs",
                "initial_state",
                "overrides",
                "io",
                "can",
                "serial",
                "allow_default_inputs",
            ],
        )?;
        for (section, keys) in [
            ("initial_state", &["channel", "value"][..]),
            ("inputs", &["channel", "const", "series"][..]),
            ("overrides", &["channel", "const", "series"][..]),
            ("io", &["call", "script", "offset", "const", "series"][..]),
        ] {
            if let Some(entries) = document.get(section) {
                for entry in entries.as_array().ok_or(SCENARIO_ERROR)? {
                    validate_keys(entry, keys)?;
                }
            }
        }
        Scenario::from_json_str(&document.to_string()).map_err(|_| SCENARIO_ERROR.into())
    }
}

fn validate_keys(value: &Value, allowed: &[&str]) -> Result<(), String> {
    if !value
        .as_object()
        .is_some_and(|object| object.keys().all(|key| allowed.contains(&key.as_str())))
    {
        return Err("unknown or misplaced scenario field for the installed evaluator".into());
    }
    Ok(())
}

fn tick_limit(setting: Option<std::ffi::OsString>) -> Result<Option<usize>, String> {
    setting
        .map(|raw| {
            raw.to_str()
                .and_then(|text| text.parse().ok())
                .filter(|n| *n > 0)
                .ok_or_else(|| format!("{TICK_SETTING} must be a positive integer when set"))
        })
        .transpose()
}

/// The evaluator derives an automatic whole-project rate in integer
/// millihertz. Use its grid for the optional deployment check as well.
fn automatic_rate(loaded: &Loaded) -> Result<f64, String> {
    let error = "cannot derive an exact automatic tick rate. Set base_rate_hz explicitly";
    let mut lcm = 1u64;
    let mut periodic = false;
    for (_, trigger) in loaded.triggers.iter() {
        let TriggerStatus::Periodic(rate) = trigger else {
            continue;
        };
        let mhz = rate * 1000.0;
        if !mhz.is_finite() || mhz.round() < 1.0 || (mhz.round() - mhz).abs() >= 1e-6 {
            return Err(error.into());
        }
        periodic = true;
        let n = mhz.round() as u64;
        let (mut a, mut b) = (lcm, n);
        while b != 0 {
            (a, b) = (b, a % b);
        }
        lcm = (lcm / a).checked_mul(n).ok_or(error)?;
    }
    if !periodic {
        return Err(error.into());
    }
    Ok(lcm as f64 / 1000.0)
}

fn validate_ticks(loaded: &Loaded, scenario: &Scenario, limit: usize) -> Result<(), String> {
    let rate = if scenario.base_rate_hz == 0.0 {
        automatic_rate(loaded)?
    } else {
        scenario.base_rate_hz
    };
    let ticks = (scenario.duration_s * rate).round();
    if !ticks.is_finite() || ticks >= usize::MAX as f64 || ticks as usize > limit {
        Err(format!("scenario exceeds {TICK_SETTING} ({limit} ticks)"))
    } else {
        Ok(())
    }
}

pub(crate) fn run(loaded: &Loaded, scenario: &Scenario) -> Result<(Trace, Vec<String>), String> {
    if let Some(limit) = tick_limit(std::env::var_os(TICK_SETTING))? {
        validate_ticks(loaded, scenario, limit)?;
    }
    let paths = bindings::resolve(loaded, scenario)?;
    let trace = m1_eval::runner::run(loaded, scenario).map_err(|e| {
        // Evaluator errors may contain absolute paths, source text, private
        // symbol names and values. Return an actionable category only.
        let reason = match e.root_cause() {
            EvalError::UnsupportedBuiltin { .. } | EvalError::UnsupportedBuiltinBehavior { .. } => {
                "unsupported builtin. Inspect m1_eval_coverage"
            }
            EvalError::UnsupportedConstruct { .. } => {
                "unsupported construct or invalid schedule. Check rates and m1_eval_coverage"
            }
            EvalError::UnresolvedSymbol { .. } => {
                "unresolved symbol. Check the target and project declarations"
            }
            EvalError::MissingCalibration { .. } => {
                "missing calibration. Check the selected parameter configuration"
            }
            EvalError::MissingInput { .. } => {
                "missing input. Supply an initial value or input series"
            }
            EvalError::MissingHardwareMetadata { .. } => {
                "missing hardware metadata. Supply a scenario io entry"
            }
            EvalError::TypeError { .. } => "runtime type or arithmetic error",
            EvalError::BadCall { .. } => "invalid call arguments",
            EvalError::InScript { .. } => "script execution failed",
        };
        format!("simulation failed. {reason}")
    })?;
    Ok((trace, paths))
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct RunSummary {
    pub ticks: usize,
    pub last_tick_s: Option<f64>,
    pub channels: usize,
    pub external_sources: usize,
    pub defaulted_inputs: usize,
    pub hardware_routes: usize,
    /// The evaluator records periodic executions only for whole-project runs.
    pub periodic_executions: Option<usize>,
    pub can_rx: usize,
    pub can_tx: usize,
    pub serial_rx: usize,
    pub serial_tx: usize,
}

impl From<&Trace> for RunSummary {
    fn from(trace: &Trace) -> Self {
        let can_rx = trace
            .can
            .iter()
            .filter(|e| e.direction == CanTransferDirection::Rx)
            .count();
        let serial_rx = trace
            .serial
            .iter()
            .filter(|e| e.direction == SerialDirection::Rx)
            .count();
        Self {
            ticks: trace.time.len(),
            last_tick_s: trace.time.last().copied(),
            channels: trace.channels.len(),
            external_sources: trace.external.len(),
            defaulted_inputs: trace.defaulted.len(),
            hardware_routes: trace.hardware.len(),
            periodic_executions: trace
                .schedule_plan
                .as_ref()
                .map(|_| trace.schedule_executions.len()),
            can_rx,
            can_tx: trace.can.len() - can_rx,
            serial_rx,
            serial_tx: trace.serial.len() - serial_rx,
        }
    }
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct SelectedOutput {
    pub channel: String,
    pub samples: usize,
    /// True if an external source supplied this channel during the run.
    pub external: bool,
    /// Last recorded sample. A sparse column need not start at tick zero.
    pub last_value: Value,
}

fn last_value(value: &m1_eval::Value) -> Value {
    match value {
        m1_eval::Value::Bool(b) => json!(b),
        m1_eval::Value::Str(s) => json!(s),
        m1_eval::Value::Enum { member, .. } => json!(member),
        m1_eval::Value::M1(n) if n.as_f64().is_finite() => json!(n.as_f64()),
        m1_eval::Value::M1(n) => json!(n.as_f64().to_string()),
    }
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct SimulationOutcome {
    pub catalogue_target: String,
    pub project: ProjectSummary,
    pub run: RunSummary,
    /// Empty unless exact channel paths were explicitly requested.
    pub outputs: Vec<SelectedOutput>,
}

pub fn simulate(
    project: &Path,
    scenario: &ScenarioInput,
    outputs: &[String],
) -> Result<SimulationOutcome, String> {
    let scenario = scenario.parse()?;
    let snapshot = Snapshot::open(project)?;
    let (trace, _) = run(&snapshot.loaded, &scenario)?;
    let mut selected = Vec::new();
    for name in outputs.iter().collect::<BTreeSet<_>>() {
        let error =
            "requested output has no recorded samples. Use the exact canonical channel path";
        let values = trace.channels.get(name).ok_or(error)?;
        selected.push(SelectedOutput {
            channel: name.clone(),
            samples: values.len(),
            external: trace.is_external(name),
            last_value: last_value(values.last().ok_or(error)?),
        });
    }
    Ok(SimulationOutcome {
        catalogue_target: m1_typecheck::intrinsics::active_target().into(),
        project: snapshot.summary,
        run: RunSummary::from(&trace),
        outputs: selected,
    })
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Group {
    pub count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub names: Option<Vec<String>>,
}

impl Group {
    pub(crate) fn new(names: Vec<String>, include_names: bool) -> Self {
        Self {
            count: names.len(),
            names: include_names.then_some(names),
        }
    }
}

/// Capability and trigger coverage, independent of any particular execution.
#[derive(Debug, Serialize, JsonSchema)]
pub struct CoverageOutcome {
    pub catalogue_target: String,
    pub project: ProjectSummary,
    pub supported: Group,
    pub assumed: Group,
    pub adapter_backed: Group,
    pub stubbed: Group,
    pub unsupported: Group,
    pub schedule_available: bool,
    pub periodic: Group,
    pub startup: Group,
    pub helpers: Group,
    pub unscheduled: Group,
    pub unresolved_triggers: Group,
}

pub fn coverage(project: &Path, include_names: bool) -> Result<CoverageOutcome, String> {
    let snapshot = Snapshot::open(project)?;
    let report = CoverageReport::analyse_loaded(&snapshot.loaded);
    let group = |names| Group::new(names, include_names);
    let items =
        |items: Vec<m1_eval::CoverageItem>| group(items.into_iter().map(|i| i.name).collect());
    Ok(CoverageOutcome {
        catalogue_target: m1_typecheck::intrinsics::active_target().into(),
        project: snapshot.summary,
        supported: items(report.supported),
        assumed: items(report.assumed),
        adapter_backed: items(report.adapter_backed),
        stubbed: items(report.stubbed),
        unsupported: items(report.unsupported),
        schedule_available: report.schedule_plan.is_some(),
        periodic: group(
            report
                .schedule
                .into_iter()
                .filter_map(|(name, rate)| rate.map(|_| name))
                .collect(),
        ),
        startup: group(report.startup),
        helpers: group(report.helpers),
        unscheduled: group(report.unscheduled),
        unresolved_triggers: group(report.unresolved.into_iter().map(|u| u.function).collect()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tick_budget_is_opt_in_and_invalid_settings_are_errors() {
        assert_eq!(tick_limit(None).unwrap(), None);
        assert_eq!(tick_limit(Some("200".into())).unwrap(), Some(200));
        for invalid in ["", "-1", "0", "1.1", "unlimited"] {
            assert!(
                tick_limit(Some(invalid.into()))
                    .unwrap_err()
                    .contains(TICK_SETTING)
            );
        }
    }
}
