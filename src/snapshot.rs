//! Prepare the exact, selected evaluator inputs. The tagged evaluator accepts
//! paths and follows links recursively, so it must never walk the client tree.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::Path;

use schemars::JsonSchema;
use serde::Serialize;

use crate::inputs::{self, ProjectInputs};

/// Counts only. Simulation reports must not expose absolute paths or names.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ProjectSummary {
    pub scripts: usize,
    pub dbcs: usize,
    pub configuration_loaded: bool,
    pub nested_projects: usize,
    pub skipped_links: usize,
}

pub(crate) struct Snapshot {
    pub loaded: m1_eval::Loaded,
    pub summary: ProjectSummary,
}

/// Optional source index for comparing two snapshots. Script bodies already
/// live in the evaluator's parsed model, so keep only their relative paths.
#[derive(Default)]
pub(crate) struct SourceIndex {
    pub project: String,
    pub config: Option<String>,
    pub scripts: BTreeMap<String, String>,
    pub dbcs: BTreeMap<String, String>,
}

fn portable_path(path: &Path) -> Result<String, String> {
    path.iter()
        .map(|p| p.to_str().ok_or(SOURCE_ERROR))
        .collect::<Result<Vec<_>, _>>()
        .map(|parts| parts.join("/"))
        .map_err(String::from)
}

const TEMP_ERROR: &str = "cannot prepare a private evaluator snapshot";
const SOURCE_ERROR: &str = "cannot read a regular project input within the 64 MiB file limit";
const PROJECT_ERROR: &str =
    "invalid evaluator project. Check the project, scripts, calibration and DBC inputs";
const NAME_ERROR: &str = "ambiguous or invalid project script filename";

fn tempdir() -> Result<tempfile::TempDir, String> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("m1-mcp-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    builder.tempdir().map_err(|_| TEMP_ERROR.into())
}

fn write(path: &Path, body: &str) -> Result<(), String> {
    let parent = path.parent().ok_or(TEMP_ERROR)?;
    fs::create_dir_all(parent).map_err(|_| TEMP_ERROR)?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .open(path)
        .and_then(|mut f| f.write_all(body.as_bytes()))
        .map_err(|_| TEMP_ERROR.into())
}

pub(crate) fn read(path: &Path, extension: &str) -> Result<String, String> {
    if !inputs::regular_file(path, extension) {
        return Err(SOURCE_ERROR.into());
    }
    m1_workspace::read_text(path).map_err(|_| SOURCE_ERROR.into())
}

fn relative<'a>(path: &'a Path, root: &Path) -> Result<&'a Path, String> {
    let rel = path.strip_prefix(root).map_err(|_| SOURCE_ERROR)?;
    if rel.to_str().is_none()
        || !rel
            .components()
            .all(|p| matches!(p, std::path::Component::Normal(_)))
    {
        return Err(SOURCE_ERROR.into());
    }
    Ok(rel)
}

/// v0.6.2 opens only lowercase suffixes and uses exact script names as keys.
/// Match disk names to the declared spelling and normalize suffixes on the
/// private copy only. XML attributes never select files or directories.
fn script_names(xml: &mut String) -> Result<BTreeMap<String, String>, String> {
    let doc = roxmltree::Document::parse(xml).map_err(|_| PROJECT_ERROR)?;
    if !doc.descendants().any(|n| n.has_tag_name("Project")) {
        return Err(PROJECT_ERROR.into());
    }
    let mut declared = BTreeMap::new();
    let mut suffixes = Vec::new();
    for node in doc.descendants().filter(|n| n.has_tag_name("Component")) {
        let Some(attr) = node.attribute_node("Filename") else {
            continue;
        };
        let name = attr.value();
        let key = name.to_ascii_lowercase();
        if !key.ends_with(".m1scr") {
            continue;
        }
        if name.contains(['/', '\\', ':']) {
            return Err(NAME_ERROR.into());
        }
        let mut logical = name.to_owned();
        if !name.ends_with(".m1scr") {
            let range = attr.range_value();
            if !xml[range.clone()].to_ascii_lowercase().ends_with(".m1scr") {
                return Err(NAME_ERROR.into());
            }
            suffixes.push(range.end - 5..range.end);
            logical.replace_range(name.len() - 5.., "m1scr");
        }
        if declared.insert(key, logical).is_some() {
            return Err(NAME_ERROR.into());
        }
    }
    for range in suffixes {
        xml.replace_range(range, "m1scr");
    }
    Ok(declared)
}

impl Snapshot {
    pub fn open(project: &Path) -> Result<Self, String> {
        Self::load(project, None, 0)
    }

    pub fn load(
        project: &Path,
        mut index: Option<&mut SourceIndex>,
        already_read: usize,
    ) -> Result<Self, String> {
        let inputs = ProjectInputs::discover(project)?;
        inputs::check_script_count(already_read + inputs.scripts.len())?;
        let root = inputs::project_dir(project);
        let config = inputs::configuration(project)?;
        let temp = tempdir()?;
        let staged = temp.path().join(m1_workspace::PROJECT_FILE);
        let mut xml = read(project, "m1prj")?;
        if let Some(sources) = &mut index {
            sources.project = xml.clone();
        }
        let names = script_names(&mut xml)?;
        write(&staged, &xml)?;
        let mut seen = BTreeSet::new();
        for script in &inputs.scripts {
            let path = relative(script, root)?;
            let basename = path
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or(NAME_ERROR)?;
            let key = basename.to_ascii_lowercase();
            if !seen.insert(key.clone()) {
                return Err(NAME_ERROR.into());
            }
            let mut dest = temp.path().join(path);
            if let Some(logical) = names.get(&key) {
                dest.set_file_name(logical);
            } else {
                dest.set_extension(m1_workspace::SCRIPT_EXT);
            }
            if let Some(sources) = &mut index {
                let key = dest
                    .file_name()
                    .and_then(|n| n.to_str())
                    .ok_or(NAME_ERROR)?;
                sources.scripts.insert(key.into(), portable_path(path)?);
            }
            write(&dest, &read(script, m1_workspace::SCRIPT_EXT)?)?;
        }
        if names.keys().any(|key| !seen.contains(key)) {
            return Err("a declared script is missing or outside the selected project".into());
        }
        for dbc in &inputs.dbcs {
            let path = relative(dbc, root)?;
            let source = read(dbc, m1_workspace::DBC_EXT)?;
            write(&temp.path().join(path), &source)?;
            if let Some(sources) = &mut index {
                sources.dbcs.insert(portable_path(path)?, source);
            }
        }
        let staged_config = config
            .as_ref()
            .map(|_| temp.path().join("parameters.m1cfg"));
        if let (Some(config), Some(dest)) = (&config, &staged_config) {
            let config = read(config, m1_workspace::CONFIG_EXT)?;
            if !roxmltree::Document::parse(&config)
                .is_ok_and(|doc| doc.root_element().has_tag_name("Configuration"))
            {
                return Err("invalid parameter configuration".into());
            }
            write(dest, &config)?;
            if let Some(sources) = &mut index {
                sources.config = Some(config);
            }
        }
        // All inputs, including DBC layouts and calibration, are owned by
        // Loaded. Remove the private files before running any simulated ticks.
        let result = m1_eval::load(&staged, staged_config.as_deref());
        temp.close()
            .map_err(|_| "could not remove the private evaluator snapshot")?;
        let loaded = result.map_err(|_| PROJECT_ERROR)?;
        if loaded.scripts.len() != inputs.scripts.len()
            || index.is_some_and(|source| {
                loaded
                    .scripts
                    .iter()
                    .any(|script| !source.scripts.contains_key(&script.name))
            })
        {
            return Err("evaluator did not load every selected script".into());
        }
        if loaded
            .scripts
            .iter()
            .any(|s| s.cst.root().max_depth() > m1_core::MAX_RECURSION_DEPTH)
        {
            return Err("script exceeds the M1 analysis recursion depth".into());
        }
        Ok(Self {
            loaded,
            summary: ProjectSummary {
                scripts: inputs.scripts.len(),
                dbcs: inputs.dbcs.len(),
                configuration_loaded: config.is_some(),
                nested_projects: inputs.nested_projects,
                skipped_links: inputs.skipped_links,
            },
        })
    }
}

#[cfg(all(unix, test))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn evaluator_copies_are_private_and_removed_on_drop() {
        let temp = tempdir().unwrap();
        let root = temp.path().to_owned();
        let file = root.join("script.m1scr");
        write(&file, "Out = 0;").unwrap();
        for path in [&root, &file] {
            assert_eq!(path.metadata().unwrap().permissions().mode() & 0o077, 0);
        }
        drop(temp);
        assert!(!root.exists());
    }
}
