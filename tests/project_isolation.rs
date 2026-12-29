use std::fs;
use std::path::{Path, PathBuf};

use m1_mcp::analyze::{Input, typecheck};
use m1_mcp::loader::{ConfigurationLoad, load_project_full, load_project_full_with_inline};
use m1_mcp::{can, completeness, project_check, symbols};

fn project(root: &Path) -> PathBuf {
    fs::create_dir_all(root).unwrap();
    let path = root.join("Project.m1prj");
    fs::write(
        &path,
        r#"<Project><ComponentStream><List>
        <Component Classname="BuiltIn.FuncUser" Name="Root.Update" Filename="Update.m1scr"/>
        </List></ComponentStream></Project>"#,
    )
    .unwrap();
    path
}

#[test]
fn checks_share_nested_boundaries_and_case_insensitive_discovery() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let top = project(root);
    let inner = root.join("vendor/version");
    let nested = project(&inner);
    fs::rename(nested, inner.join("PROJECT.M1PRJ")).unwrap();
    fs::write(inner.join("Update.m1scr"), "if (").unwrap();
    fs::write(inner.join("private.m1dbc"), "<broken").unwrap();
    fs::create_dir(root.join(".git")).unwrap();
    fs::write(root.join(".git/Other.m1scr"), "if (").unwrap();
    fs::write(root.join("vendor/Update.m1scr"), "Out = 1;").unwrap();
    fs::write(root.join("vendor/Extra.M1SCR"), "Out = 2;").unwrap();
    fs::write(root.join("vendor/Bus.M1DBC"), "<broken").unwrap();

    let check = project_check::check_project(&top, &Default::default()).unwrap();
    assert_eq!(check.files.len(), 2);
    for report in [
        check.load_report,
        symbols::list(&top, None, 0).unwrap().load_report,
        completeness::analyze_project(&top, None)
            .unwrap()
            .load_report,
        can::inspect(&top, None, 0).unwrap().load_report,
        typecheck(&Input::Path(root.join("vendor/Update.m1scr")), Some(&top))
            .unwrap()
            .load_report
            .unwrap(),
    ] {
        assert_eq!(report.script_count, 2);
        assert_eq!(report.nested_projects, 1);
        assert_eq!(report.skipped_dbcs.len(), 1);
        assert!(Path::new(&report.skipped_dbcs[0].path).ends_with("Bus.M1DBC"));
        assert!(!serde_json::to_string(&report).unwrap().contains("private"));
    }
}

#[test]
fn selected_project_cannot_read_or_substitute_a_foreign_script() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("selected");
    let top = project(&root);
    let child = project(&root.join("nested"));
    let sibling = project(&temp.path().join("sibling"));
    for file in [child, sibling] {
        let path = file.with_file_name("Update.m1scr");
        fs::write(&path, "Out = 1234;").unwrap();
        for input in [
            Input::Path(path.clone()),
            Input::Inline {
                source: "Out = 1;".into(),
                context_path: Some(path.clone()),
            },
        ] {
            let error = typecheck(&input, Some(&top)).unwrap_err();
            assert!(error.contains("selected project"));
            assert!(!error.contains(&temp.path().display().to_string()));
        }
    }
}

#[test]
fn versioned_projects_can_share_a_tune_until_another_project_boundary() {
    let temp = tempfile::tempdir().unwrap();
    let top = project(&temp.path().join("release"));
    let child = project(&temp.path().join("release/nested"));
    let config = temp.path().join("PARAMETERS.M1CFG");
    fs::write(&config, "<Configuration/>").unwrap();
    fs::write(temp.path().join("backup.m1cfg"), "<broken").unwrap();
    assert!(matches!(
        load_project_full(&top).unwrap().report.configuration,
        ConfigurationLoad::Loaded { .. }
    ));
    assert_eq!(
        load_project_full(&child).unwrap().report.configuration,
        ConfigurationLoad::Missing
    );
    fs::create_dir(temp.path().join("release/.git")).unwrap();
    assert_eq!(
        load_project_full(&top).unwrap().report.configuration,
        ConfigurationLoad::Missing
    );
}

#[test]
fn unsaved_source_cannot_silently_shadow_another_script() {
    let temp = tempfile::tempdir().unwrap();
    let top = project(temp.path());
    let existing = temp.path().join("Update.m1scr");
    fs::write(&existing, "Out = 1;").unwrap();
    let unsaved = temp.path().join("folder/Update.m1scr");
    assert!(load_project_full_with_inline(&top, Some((&unsaved, "Out = 2;"))).is_err());
    assert!(!unsaved.exists());
    let same = temp.path().join("folder/../Update.m1scr");
    let loaded = load_project_full_with_inline(&top, Some((&same, "Out = 3;"))).unwrap();
    assert_eq!(loaded.scripts.len(), 1);
    assert_eq!(loaded.scripts[0].cst.source(), "Out = 3;");
    assert_eq!(fs::read_to_string(existing).unwrap(), "Out = 1;");
}

#[cfg(unix)]
#[test]
fn links_do_not_extend_project_ownership() {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("selected");
    let top = project(&root);
    let private = project(&temp.path().join("private"));
    fs::write(private.with_file_name("Update.m1scr"), "Out = 1234;").unwrap();
    symlink(private.parent().unwrap(), root.join("linked")).unwrap();
    symlink(
        private.with_file_name("Update.m1scr"),
        root.join("Update.m1scr"),
    )
    .unwrap();
    symlink(&private, root.join("Other.m1prj")).unwrap();
    let loaded = load_project_full(&top).unwrap();
    assert_eq!(loaded.report.skipped_links, 3);
    assert!(loaded.scripts.is_empty());
    assert!(load_project_full(&root.join("Other.m1prj")).is_err());
    for path in ["Update.m1scr", "linked/Update.m1scr"] {
        assert!(typecheck(&Input::Path(root.join(path)), Some(&top)).is_err());
    }
}
