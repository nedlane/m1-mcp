//! Compare two calibration exports without returning either tune. Numeric
//! storage and table site ordering come from the same parser as simulation.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use m1_eval::{CalTable, Calibration, M1Scalar};
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::{Value, json};

use crate::snapshot;

const INVALID: &str =
    "invalid .m1cfg export. Check cell types, table sites and unique parameter and table names";

#[derive(Debug, PartialEq)]
enum Content {
    Numeric(M1Scalar),
    Text(String),
    Table(CalTable),
}

#[derive(Debug, PartialEq)]
struct Entry {
    content: Content,
    // Parameter cell or X/Y/Z/Body storage type and unit, in semantic order.
    metadata: Vec<(String, String)>,
}

type Index = BTreeMap<String, Entry>;

fn metadata(node: roxmltree::Node<'_, '_>) -> (String, String) {
    (
        node.attribute("Type").unwrap_or_default().into(),
        node.attribute("Unit").unwrap_or_default().into(),
    )
}

fn parse(xml: Option<&str>) -> Result<Index, String> {
    let Some(xml) = xml else {
        return Ok(Index::new());
    };
    let doc = roxmltree::Document::parse(xml).map_err(|_| INVALID)?;
    if !doc.root_element().has_tag_name("Configuration") {
        return Err(INVALID.into());
    }
    let mut model = Calibration::from_m1cfg_str(xml).map_err(|_| INVALID)?;
    let mut entries = Index::new();
    for node in doc
        .descendants()
        .filter(|n| n.has_tag_name("Parameter") || n.has_tag_name("Table"))
    {
        let name = node
            .attribute("Name")
            .filter(|name| !name.trim().is_empty())
            .ok_or(INVALID)?;
        let path = m1_workspace::qualify_root(name).into_owned();
        let entry = if node.has_tag_name("Parameter") {
            let mut cells = node.children().filter(|n| n.has_tag_name("Cell"));
            let cell = cells.next().ok_or(INVALID)?;
            if cells.next().is_some() {
                return Err(INVALID.into());
            }
            let text = cell
                .text()
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .ok_or(INVALID)?;
            let content = match model.params.remove(name) {
                Some(value) => Content::Numeric(value),
                None => Content::Text(text.into()), // named enum or Boolean
            };
            Entry {
                content,
                metadata: vec![metadata(cell)],
            }
        } else {
            let mut meta = Vec::new();
            for tag in ["X", "Y", "Z", "Body"] {
                let mut sections = node.children().filter(|n| n.has_tag_name(tag));
                if let Some(section) = sections.next() {
                    let mut lists = section.children().filter(|n| n.has_tag_name("Cells"));
                    meta.push(metadata(lists.next().ok_or(INVALID)?));
                    if lists.next().is_some() || sections.next().is_some() {
                        return Err(INVALID.into());
                    }
                }
            }
            Entry {
                content: Content::Table(model.tables.remove(name).ok_or(INVALID)?),
                metadata: meta,
            }
        };
        if entries.insert(path, entry).is_some() {
            return Err(INVALID.into());
        }
    }
    Ok(entries)
}

/// Apply the comparison tool's canonical-name and cell checks before the
/// evaluator can silently overwrite duplicate parameters in a snapshot.
pub(crate) fn validate(xml: &str) -> Result<(), String> {
    parse(Some(xml)).map(drop)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Added,
    Removed,
    Modified,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct CalibrationChange {
    pub path: String,
    pub change: ChangeKind,
    /// Storage type or unit changed on a parameter, axis or body.
    pub metadata_changed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub axes_changed: Option<bool>,
    /// A body count is comparable only for identical, ordered axes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changed_body_cells: Option<usize>,
}

#[derive(Debug, Default, Serialize, JsonSchema)]
pub struct Changes {
    pub added: usize,
    pub removed: usize,
    pub modified: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<Vec<CalibrationChange>>,
}

impl Changes {
    fn new(include_names: bool) -> Self {
        Self {
            details: include_names.then(Vec::new),
            ..Self::default()
        }
    }

    fn record(&mut self, path: &str, before: Option<&Entry>, after: Option<&Entry>) {
        if before == after {
            return;
        }
        let change = match (before, after) {
            (None, _) => {
                self.added += 1;
                ChangeKind::Added
            }
            (_, None) => {
                self.removed += 1;
                ChangeKind::Removed
            }
            _ => {
                self.modified += 1;
                ChangeKind::Modified
            }
        };
        let Some(details) = &mut self.details else {
            return;
        };
        let mut item = CalibrationChange {
            path: path.into(),
            change,
            metadata_changed: false,
            axes_changed: None,
            changed_body_cells: None,
        };
        if let (Some(a), Some(b)) = (before, after) {
            item.metadata_changed = a.metadata != b.metadata;
            if let (Content::Table(a), Content::Table(b)) = (&a.content, &b.content) {
                item.axes_changed = Some(a.axes != b.axes);
                if a.axes == b.axes {
                    item.changed_body_cells =
                        Some(a.body.iter().zip(&b.body).filter(|(x, y)| x != y).count());
                }
            }
        }
        details.push(item);
    }
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ParameterValue {
    pub value: Value,
    pub storage_type: String,
    pub unit: String,
}

fn parameter(entry: Option<&Entry>) -> Result<Option<ParameterValue>, String> {
    let Some(entry) = entry else { return Ok(None) };
    let value = match &entry.content {
        Content::Numeric(scalar) => json!(scalar.as_f64()),
        Content::Text(text) => json!(text),
        Content::Table(_) => return Err("value selection accepts only scalar parameters".into()),
    };
    let (storage_type, unit) = entry.metadata.first().ok_or(INVALID)?.clone();
    Ok(Some(ParameterValue {
        value,
        storage_type,
        unit,
    }))
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ParameterPair {
    pub before: Option<ParameterValue>,
    pub after: Option<ParameterValue>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct CalibrationOutcome {
    pub parameters: Changes,
    pub tables: Changes,
    /// Empty by default. Never contains a table, constants or a source path.
    pub selected_values: BTreeMap<String, ParameterPair>,
}

pub(crate) fn compare_xml(
    before: Option<&str>,
    after: Option<&str>,
    include_names: bool,
    parameters: &[String],
) -> Result<CalibrationOutcome, String> {
    let (a, b) = (parse(before)?, parse(after)?);
    let mut outcome = CalibrationOutcome {
        parameters: Changes::new(include_names),
        tables: Changes::new(include_names),
        selected_values: BTreeMap::new(),
    };
    for name in a.keys().chain(b.keys()).collect::<BTreeSet<_>>() {
        let old = a.get(name);
        let new = b.get(name);
        // Converting a scalar into a table removes one and adds the other.
        let table = |e: &&Entry| matches!(e.content, Content::Table(_));
        outcome
            .tables
            .record(name, old.filter(table), new.filter(table));
        outcome
            .parameters
            .record(name, old.filter(|e| !table(e)), new.filter(|e| !table(e)));
    }
    for name in parameters {
        let path = m1_workspace::qualify_root(name);
        let before = parameter(a.get(path.as_ref()))?;
        let after = parameter(b.get(path.as_ref()))?;
        if before.is_none() && after.is_none() {
            return Err("selected parameter is absent from both calibrations".into());
        }
        outcome
            .selected_values
            .insert(path.into_owned(), ParameterPair { before, after });
    }
    Ok(outcome)
}

/// Compare two explicit, local calibration exports without executing scripts.
pub fn compare(
    before: &Path,
    after: &Path,
    include_names: bool,
    parameters: &[String],
) -> Result<CalibrationOutcome, String> {
    let read = |path: &Path| {
        snapshot::read(path, m1_workspace::CONFIG_EXT)
            .map_err(|_| "select two readable, regular .m1cfg files within the 64 MiB file limit")
    };
    let (before, after) = (read(before)?, read(after)?);
    compare_xml(Some(&before), Some(&after), include_names, parameters)
}
