//! Compare two local revisions without invoking Git or accepting shell input.
//! Report file edits, static dependents and observed behavior separately.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use m1_core::{Field, Kind};
use m1_eval::{Loaded, Target, Trace};
use m1_typecheck::symbols::SymbolKind;
use schemars::JsonSchema;
use serde::Serialize;

use crate::calibration::{self, CalibrationOutcome};
use crate::simulation::{self, Group, ProjectSummary, RunSummary, ScenarioInput};
use crate::snapshot::{Snapshot, SourceIndex};

type Names = BTreeSet<String>;

#[derive(Debug, Serialize, JsonSchema)]
pub struct FileChanges {
    pub added: Group,
    pub removed: Group,
    pub modified: Group,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Edits {
    pub project_file_changed: bool,
    pub project_components: Group,
    pub scripts: FileChanges,
    pub dbcs: FileChanges,
    pub configuration_file_changed: bool,
    pub calibration: CalibrationOutcome,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Dependents {
    /// Scripts reached from changed symbols or writes, excluding edited scripts.
    pub scripts: Group,
    /// Writes from edited scripts and their possible dependents.
    pub written_symbols: Group,
    /// DBC file edits are listed directly and do not imply specific script edges.
    pub dbc_changes_untraced: bool,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Observation {
    pub before: RunSummary,
    pub after: RunSummary,
    pub same_time_grid: bool,
    pub added_channels: Group,
    pub removed_channels: Group,
    pub changed_channels: Group,
    /// Common columns with sparse samples or different time grids.
    pub uncompared_channels: Group,
    pub can_transfers_changed: bool,
    pub serial_transfers_changed: bool,
    pub periodic_executions_changed: bool,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ImpactOutcome {
    pub catalogue_target: String,
    pub before: ProjectSummary,
    pub after: ProjectSummary,
    pub edits: Edits,
    pub potential_dependents: Dependents,
    /// Present only when the caller supplied a scenario for both revisions.
    pub observed: Option<Observation>,
}

fn group(names: Names, include_names: bool) -> Group {
    Group::new(names.into_iter().collect(), include_names)
}

fn differences<T: PartialEq>(
    a: &BTreeMap<String, T>,
    b: &BTreeMap<String, T>,
    include_names: bool,
) -> (FileChanges, Names) {
    let mut added = Names::new();
    let mut removed = Names::new();
    let mut modified = Names::new();
    for (name, old) in a {
        match b.get(name) {
            None => {
                removed.insert(name.clone());
            }
            Some(new) if old != new => {
                modified.insert(name.clone());
            }
            _ => (),
        }
    }
    added.extend(b.keys().filter(|name| !a.contains_key(*name)).cloned());
    let all = added
        .iter()
        .chain(&removed)
        .chain(&modified)
        .cloned()
        .collect();
    (
        FileChanges {
            added: group(added, include_names),
            removed: group(removed, include_names),
            modified: group(modified, include_names),
        },
        all,
    )
}

fn components(xml: &str) -> Result<BTreeMap<String, Vec<&str>>, String> {
    let doc = roxmltree::Document::parse(xml).map_err(|_| "invalid project XML")?;
    let mut result = BTreeMap::<String, Vec<&str>>::new();
    for node in doc
        .descendants()
        .filter(|node| node.has_tag_name("Component"))
    {
        if let Some(name) = node.attribute("Name") {
            result
                .entry(name.into())
                .or_default()
                .push(&xml[node.range()]);
        }
    }
    Ok(result)
}

struct Revision {
    snapshot: Snapshot,
    sources: SourceIndex,
}

impl Revision {
    fn open(project: &Path, used: usize) -> Result<Self, String> {
        let mut sources = SourceIndex::default();
        let snapshot = Snapshot::load(project, Some(&mut sources), used)?;
        Ok(Self { snapshot, sources })
    }

    fn scripts(&self) -> BTreeMap<String, &str> {
        self.snapshot
            .loaded
            .scripts
            .iter()
            .map(|script| {
                (
                    self.sources.scripts[&script.name].clone(),
                    script.cst.source(),
                )
            })
            .collect()
    }
}

/// A scheduler deliberately omits some dependencies, notably table lookups
/// and GetUnscheduled. They can still affect a script after a retune. Use
/// resolved receivers and helper calls in addition to the evaluator I/O sets.
fn extra_reads(model: &Loaded, script: &m1_typecheck::parsed::ParsedScript, reads: &mut Names) {
    let group = model.project.group_for_script(&script.name);
    let function = model.project.function_symbol_for_script(&script.name);
    let mut locals = HashMap::new();
    for node in script.cst.root().descendants() {
        if node.kind() == Kind::LocalDeclaration
            && let Some(name) = node.child_by_field(Field::Name)
        {
            locals.insert(name.text().into(), m1_eval::Value::Bool(false));
        }
        if node.kind() != Kind::CallExpression {
            continue;
        }
        let Some(callee) = node.child_by_field(Field::Function) else {
            continue;
        };
        let resolve = |text: &str| {
            let anchored;
            let path = if let (Some(rest), Some(group)) = (text.strip_prefix("This."), &group) {
                anchored = format!("{group}.{rest}");
                anchored.as_str()
            } else {
                text
            };
            m1_eval::classify(
                path,
                group.as_deref(),
                function.as_deref(),
                &model.project,
                &locals,
            )
        };
        if let Target::Symbol(path) = resolve(callee.text())
            && model
                .project
                .symbols()
                .get(&path)
                .is_some_and(|s| matches!(s.kind, SymbolKind::Function | SymbolKind::Method))
        {
            reads.insert(path);
        }
        if let Some((receiver, "Get" | "Lookup" | "GetUnscheduled")) =
            callee.text().rsplit_once('.')
            && let Target::Symbol(path) = resolve(receiver)
        {
            reads.insert(path);
        }
    }
}

#[derive(Default)]
struct Reachable {
    scripts: Names,
    writes: Names,
}

/// Walk each revision's graph independently. Combining edges first could
/// invent a path which exists in neither revision.
fn propagate(revision: &Revision, scripts: &Names, symbols: &Names, out: &mut Reachable) {
    let model = &revision.snapshot.loaded;
    let mut edges = BTreeMap::<String, Vec<usize>>::new();
    let mut nodes = Vec::new();
    let mut pending = Vec::new();
    for (index, script) in model.scripts.iter().enumerate() {
        let file = &revision.sources.scripts[&script.name];
        let group = model.project.group_for_script(&script.name);
        let function = model.project.function_symbol_for_script(&script.name);
        let mut io = m1_eval::io_sets(script, &model.project, group.as_deref());
        extra_reads(model, script, &mut io.reads);
        if scripts.contains(file) || function.as_ref().is_some_and(|name| symbols.contains(name)) {
            pending.push(index);
        }
        for read in io.reads {
            edges.entry(read).or_default().push(index);
        }
        nodes.push((file, function, io.writes));
    }
    for symbol in symbols {
        pending.extend(edges.get(symbol).into_iter().flatten().copied());
    }
    let mut visited = BTreeSet::new();
    while let Some(index) = pending.pop() {
        if !visited.insert(index) {
            continue;
        }
        let (file, function, writes) = &nodes[index];
        if !scripts.contains(*file) {
            out.scripts.insert((*file).clone());
        }
        out.writes.extend(writes.iter().cloned());
        for name in writes.iter().chain(function) {
            pending.extend(edges.get(name).into_iter().flatten().copied());
        }
    }
}

fn same_values(a: &m1_eval::Value, b: &m1_eval::Value, before: &Loaded, after: &Loaded) -> bool {
    // Enum table indices are local to a model and may shift between revisions.
    if let (m1_eval::Value::Enum { member: old, .. }, m1_eval::Value::Enum { member: new, .. }) =
        (a, b)
    {
        return old == new
            && a.as_enum_int(&before.project).ok() == b.as_enum_int(&after.project).ok();
    }
    a == b
}

fn observe(
    before: &Loaded,
    after: &Loaded,
    scenario: &m1_eval::Scenario,
    include_names: bool,
) -> Result<Observation, String> {
    let (a, inputs_a) = simulation::run(before, scenario).map_err(|e| format!("baseline {e}"))?;
    let (b, inputs_b) = simulation::run(after, scenario).map_err(|e| format!("candidate {e}"))?;
    if inputs_a != inputs_b {
        return Err(
            "scenario inputs resolve differently across revisions. Use absolute channel paths"
                .into(),
        );
    }
    let same_time_grid = a.time == b.time;
    let (mut added, mut removed, mut changed, mut other) =
        (Names::new(), Names::new(), Names::new(), Names::new());
    for (name, column) in &a.channels {
        match b.channels.get(name) {
            None => {
                removed.insert(name.clone());
            }
            Some(values)
                if !same_time_grid
                    || column.len() != a.time.len()
                    || values.len() != b.time.len() =>
            {
                other.insert(name.clone());
            }
            Some(values)
                if column
                    .iter()
                    .zip(values)
                    .any(|(x, y)| !same_values(x, y, before, after)) =>
            {
                changed.insert(name.clone());
            }
            _ => (),
        }
    }
    added.extend(
        b.channels
            .keys()
            .filter(|key| !a.channels.contains_key(*key))
            .cloned(),
    );
    Ok(Observation {
        before: RunSummary::from(&a),
        after: RunSummary::from(&b),
        same_time_grid,
        added_channels: group(added, include_names),
        removed_channels: group(removed, include_names),
        changed_channels: group(changed, include_names),
        uncompared_channels: group(other, include_names),
        can_transfers_changed: can(&a).ne(can(&b)),
        serial_transfers_changed: serial(&a).ne(serial(&b)),
        periodic_executions_changed: executions(&a).ne(executions(&b)),
    })
}

// Compare transfers, not internal handles, source offsets or comments.
fn can(
    trace: &Trace,
) -> impl Iterator<
    Item = (
        m1_eval::CanTransferDirection,
        m1_eval::EvalPhase,
        f64,
        i32,
        u32,
        m1_eval::CanFrameFormat,
        &[u8],
    ),
> {
    trace.can.iter().map(|event| {
        (
            event.direction,
            event.time.phase,
            event.time.elapsed_s,
            event.bus,
            event.frame_id,
            event.format,
            event.bytes.as_slice(),
        )
    })
}

fn serial(
    trace: &Trace,
) -> impl Iterator<
    Item = (
        m1_eval::SerialDirection,
        m1_eval::EvalPhase,
        f64,
        i32,
        &[u8],
    ),
> {
    trace.serial.iter().map(|event| {
        (
            event.direction,
            event.time.phase,
            event.time.elapsed_s,
            event.port,
            event.bytes.as_slice(),
        )
    })
}

fn executions(trace: &Trace) -> impl Iterator<Item = (&str, f64)> {
    trace
        .schedule_executions
        .iter()
        .map(|e| (e.function.as_str(), e.time.elapsed_s))
}

/// Compare the baseline to the candidate. The caller supplies two local project
/// files. The server never checks out code, invokes a shell or writes a project.
pub fn compare(
    before: &Path,
    after: &Path,
    scenario: Option<&ScenarioInput>,
    include_names: bool,
) -> Result<ImpactOutcome, String> {
    let scenario = scenario.map(ScenarioInput::parse).transpose()?;
    let a = Revision::open(before, 0).map_err(|e| format!("baseline {e}"))?;
    let b =
        Revision::open(after, a.snapshot.summary.scripts).map_err(|e| format!("candidate {e}"))?;
    let (scripts, edited) = differences(&a.scripts(), &b.scripts(), include_names);
    let (dbcs, dbc_edits) = differences(&a.sources.dbcs, &b.sources.dbcs, include_names);
    let (_, components) = differences(
        &components(&a.sources.project)?,
        &components(&b.sources.project)?,
        false,
    );
    let mut calibration = calibration::compare_xml(
        a.sources.config.as_deref(),
        b.sources.config.as_deref(),
        true,
        &[],
    )?;
    let mut symbols = components.clone();
    for changes in [&mut calibration.parameters, &mut calibration.tables] {
        if let Some(details) = &changes.details {
            symbols.extend(details.iter().map(|c| c.path.clone()));
        }
        if !include_names {
            changes.details = None;
        }
    }
    let mut reachable = Reachable::default();
    for revision in [&a, &b] {
        propagate(revision, &edited, &symbols, &mut reachable);
    }
    let observed = scenario
        .as_ref()
        .map(|scenario| {
            observe(
                &a.snapshot.loaded,
                &b.snapshot.loaded,
                scenario,
                include_names,
            )
        })
        .transpose()?;
    Ok(ImpactOutcome {
        catalogue_target: m1_typecheck::intrinsics::active_target().into(),
        before: a.snapshot.summary,
        after: b.snapshot.summary,
        edits: Edits {
            project_file_changed: a.sources.project != b.sources.project,
            project_components: group(components, include_names),
            scripts,
            dbcs,
            configuration_file_changed: a.sources.config != b.sources.config,
            calibration,
        },
        potential_dependents: Dependents {
            scripts: group(reachable.scripts, include_names),
            written_symbols: group(reachable.writes, include_names),
            dbc_changes_untraced: !dbc_edits.is_empty(),
        },
        observed,
    })
}
