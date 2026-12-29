//! One ownership rule for project checks, unsaved buffers and simulations.
//! The tagged workspace extension walkers span every project below a root.

use std::ffi::OsString;
use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::limits;

// Preserve the traversal bound of the pinned workspace release. At the
// boundary, surface incomplete discovery instead of reporting a clean tree.
const MAX_WALK_DEPTH: usize = 64;

#[derive(Default)]
pub(crate) struct ProjectInputs {
    pub scripts: Vec<PathBuf>,
    pub dbcs: Vec<PathBuf>,
    pub nested_projects: usize,
    pub skipped_links: usize,
}

pub(crate) fn project_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

pub(crate) fn regular_file(path: &Path, extension: &str) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case(extension))
        && path.symlink_metadata().is_ok_and(|meta| meta.is_file())
}

pub(crate) fn check_script_count(count: usize) -> Result<(), String> {
    if count > limits::MAX_PROJECT_SCRIPTS {
        return Err(format!(
            "project has at least {count} .m1scr files, which exceeds the {} script per-request limit. Narrow the project or run the CLI directly",
            limits::MAX_PROJECT_SCRIPTS
        ));
    }
    Ok(())
}

fn entries(dir: &Path) -> Result<Vec<fs::DirEntry>, String> {
    fs::read_dir(dir)
        .and_then(|entries| entries.collect())
        .map_err(|_| "cannot enumerate a project directory".into())
}

fn marker(entries: &[fs::DirEntry]) -> Result<bool, String> {
    for entry in entries {
        if entry
            .file_name()
            .eq_ignore_ascii_case(m1_workspace::PROJECT_FILE)
            && entry
                .file_type()
                .map_err(|_| "cannot inspect project marker")?
                .is_file()
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn checked_root(project: &Path) -> Result<&Path, String> {
    let root = project_dir(project);
    if !regular_file(project, "m1prj") || !root.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return Err(
            "failed to load project. Select a regular .m1prj in a project directory".into(),
        );
    }
    Ok(root)
}

impl ProjectInputs {
    pub fn discover(project: &Path) -> Result<Self, String> {
        let root = checked_root(project)?;
        let mut inputs = Self::default();
        let mut pending = vec![(root.to_path_buf(), 0)];
        while let Some((dir, depth)) = pending.pop() {
            if depth > MAX_WALK_DEPTH {
                return Err(format!(
                    "project discovery exceeds directory depth {MAX_WALK_DEPTH}"
                ));
            }
            let children = entries(&dir)?;
            if depth > 0 && marker(&children)? {
                inputs.nested_projects += 1;
                continue;
            }
            for entry in children {
                if entry.file_name().eq_ignore_ascii_case(".git") {
                    continue;
                }
                let path = entry.path();
                let kind = entry
                    .file_type()
                    .map_err(|_| "cannot inspect a project input")?;
                if kind.is_symlink() {
                    inputs.skipped_links += 1;
                } else if kind.is_dir() {
                    pending.push((path, depth + 1));
                } else if let Some(ext) = path.extension() {
                    let dest = if ext.eq_ignore_ascii_case(m1_workspace::SCRIPT_EXT) {
                        &mut inputs.scripts
                    } else if ext.eq_ignore_ascii_case(m1_workspace::DBC_EXT) {
                        &mut inputs.dbcs
                    } else {
                        continue;
                    };
                    if !kind.is_file() {
                        return Err("expected a regular project input file".into());
                    }
                    dest.push(path);
                    check_script_count(inputs.scripts.len())?;
                }
            }
        }
        inputs.scripts.sort();
        inputs.dbcs.sort();
        Ok(inputs)
    }
}

// Match m1-workspace's calibration precedence until the next tagged release.
fn preferred_config(configs: Vec<OsString>) -> Option<OsString> {
    const CANONICAL: &str = "parameters.m1cfg";
    configs
        .into_iter()
        .map(|name| {
            (
                name != CANONICAL,
                !name.eq_ignore_ascii_case(CANONICAL),
                name,
            )
        })
        .min()
        .map(|(_, _, name)| name)
}

/// Keep root-level calibration exports for versioned project subdirectories.
/// A nested project cannot implicitly borrow its enclosing project's tune.
pub(crate) fn configuration(project: &Path) -> Result<Option<PathBuf>, String> {
    let root = project_dir(project);
    let absolute = root
        .canonicalize()
        .map_err(|_| "cannot resolve project directory")?;
    for (level, dir) in absolute.ancestors().enumerate() {
        let children = entries(dir)?;
        if level > 0 && marker(&children)? {
            break;
        }
        let mut configs = Vec::new();
        let mut repo = false;
        for child in children {
            let name = child.file_name();
            repo |= name.eq_ignore_ascii_case(".git");
            if Path::new(&name)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case(m1_workspace::CONFIG_EXT))
            {
                let kind = child
                    .file_type()
                    .map_err(|_| "cannot inspect parameter configuration")?;
                if kind.is_file() {
                    configs.push(name);
                }
            }
        }
        if let Some(name) = preferred_config(configs) {
            return Ok(Some(if level == 0 { root } else { dir }.join(name)));
        }
        if repo {
            break;
        }
    }
    Ok(None)
}

pub(crate) fn logical_path(path: &Path) -> Result<PathBuf, String> {
    let mut normalized = PathBuf::new();
    for part in std::path::absolute(path)
        .map_err(|_| "cannot resolve script path")?
        .components()
    {
        if part == Component::ParentDir {
            normalized.pop();
        } else {
            normalized.push(part.as_os_str());
        }
    }
    Ok(normalized)
}

/// Verify an explicit file or unsaved buffer before reading its contents or
/// discovering any of its local settings. A new buffer need not exist yet.
pub(crate) fn check_script(project: &Path, path: &Path, inline: bool) -> Result<(), String> {
    let invalid = "script must belong to the selected project";
    let root = checked_root(project)?;
    let absolute = logical_path(path)?;
    let base = logical_path(root)?;
    let relative = absolute.strip_prefix(&base).map_err(|_| invalid)?;
    if !relative
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case(m1_workspace::SCRIPT_EXT))
    {
        return Err(invalid.into());
    }
    let parent = relative.parent().ok_or(invalid)?;
    if parent
        .components()
        .any(|part| part.as_os_str().eq_ignore_ascii_case(".git"))
    {
        return Err(invalid.into());
    }
    let mut dir = root.to_path_buf();
    for part in parent.components() {
        dir.push(part);
        match dir.symlink_metadata() {
            Ok(meta) if meta.is_dir() && !marker(&entries(&dir)?)? => (),
            Err(e) if inline && e.kind() == std::io::ErrorKind::NotFound => break,
            _ => return Err(invalid.into()),
        }
    }
    // A lexical '..' through a symlink can designate a different file.
    if !inline {
        let expected = root.canonicalize().map_err(|_| invalid)?.join(relative);
        if !regular_file(path, m1_workspace::SCRIPT_EXT)
            || path.canonicalize().map_err(|_| invalid)? != expected
        {
            return Err(invalid.into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calibration_choice_is_independent_of_directory_order_and_case_folding() {
        // Some filesystems cannot store both spellings in a single directory.
        let pick =
            |names: &[&str]| preferred_config(names.iter().map(OsString::from).collect()).unwrap();
        let mut names = ["backup.m1cfg", "PARAMETERS.M1CFG", "parameters.m1cfg"];
        assert_eq!(pick(&names), "parameters.m1cfg");
        names.reverse();
        assert_eq!(pick(&names), "parameters.m1cfg");
        assert_eq!(
            pick(&["A.m1cfg", "Parameters.M1cfg", "PARAMETERS.M1CFG"]),
            "PARAMETERS.M1CFG"
        );
        assert_eq!(pick(&["z.m1cfg", "a.M1CFG"]), "a.M1CFG");
    }
}
