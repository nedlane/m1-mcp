mod common;

use std::fs;
use std::path::{Path, PathBuf};

use m1_mcp::impact::compare;
use m1_mcp::simulation::ScenarioInput;
use serde_json::json;

fn revisions(root: &Path) -> (PathBuf, PathBuf) {
    (
        common::controller(&root.join("before")),
        common::controller(&root.join("after")),
    )
}

fn scenario() -> ScenarioInput {
    serde_json::from_value(json!({
        "mode":"whole-project", "duration_s":0.04,
        "inputs":[{"channel":"Root.Bench.Speed","series":[[0,1.0],[0.02,2.0]]}]
    }))
    .unwrap()
}

#[test]
fn edits_are_separate_from_potential_and_observed_changes() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = revisions(dir.path());
    let input = dir.path().join("after/Scripts/Bench.Input.m1scr");
    fs::write(&input, "// a source-only edit\nDemand = Speed * Gain;").unwrap();
    let result = compare(&a, &b, Some(&scenario()), true).unwrap();
    assert_eq!(
        result.edits.scripts.modified.names.unwrap(),
        ["Scripts/Bench.Input.m1scr"]
    );
    assert_eq!(
        result.potential_dependents.scripts.names.unwrap(),
        ["Scripts/Bench.Output.m1scr"]
    );
    assert_eq!(result.potential_dependents.written_symbols.count, 2);
    assert_eq!(result.observed.unwrap().changed_channels.count, 0);

    fs::write(&input, "Demand = Speed * Gain + 1.0;").unwrap();
    let result = compare(&a, &b, Some(&scenario()), true).unwrap();
    let observed = result.observed.unwrap();
    assert!(observed.same_time_grid);
    assert_eq!(
        observed.changed_channels.names.unwrap(),
        ["Root.Bench.Demand", "Root.Bench.Response"]
    );
    assert!(!observed.periodic_executions_changed);
    assert!(!observed.can_transfers_changed);
    assert_eq!(observed.uncompared_channels.count, 0);
    let private = compare(&a, &b, None, false).unwrap();
    assert!(private.observed.is_none());
    let body = serde_json::to_string(&private).unwrap();
    assert!(!body.contains("Bench") && !body.contains(&dir.path().display().to_string()));
}

#[test]
fn relative_inputs_must_target_the_same_channels_in_both_revisions() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = revisions(dir.path());
    let xml = fs::read_to_string(&b)
        .unwrap()
        .replace("Root.Bench", "Root.Other");
    fs::write(&b, xml).unwrap();
    let tune = b.with_file_name("parameters.m1cfg");
    let xml = fs::read_to_string(&tune)
        .unwrap()
        .replace("Bench.Gain", "Other.Gain");
    fs::write(tune, xml).unwrap();
    let input = serde_json::from_value(json!({
        "mode":"whole-project","duration_s":0.03,"inputs":[{"channel":"Speed","const":20.0}]
    }))
    .unwrap();
    let error = compare(&a, &b, Some(&input), false).unwrap_err();
    assert!(error.contains("resolve differently"), "{error}");
    assert!(!error.contains("Other") && !error.contains("Bench"));
}

#[test]
fn retune_propagates_through_both_rates_without_disclosing_values() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = revisions(dir.path());
    let tune = b.with_file_name("parameters.m1cfg");
    fs::write(
        &tune,
        fs::read_to_string(&tune)
            .unwrap()
            .replace(">2.5<", ">17.875<"),
    )
    .unwrap();
    let result = compare(&a, &b, Some(&scenario()), true).unwrap();
    assert!(!serde_json::to_string(&result).unwrap().contains("17.875"));
    assert_eq!(result.edits.calibration.parameters.modified, 1);
    assert_eq!(result.edits.scripts.modified.count, 0);
    assert_eq!(result.potential_dependents.scripts.count, 2);
    assert_eq!(result.observed.unwrap().changed_channels.count, 2);
}

#[test]
fn no_positional_comparison_across_different_tick_grids_or_sparse_channels() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = revisions(dir.path());
    let original = fs::read_to_string(&b).unwrap();
    fs::write(&b, original.replace("100Hz", "200Hz")).unwrap();
    let result = compare(&a, &b, Some(&scenario()), true).unwrap();
    assert!(result.edits.project_file_changed);
    assert!(result.edits.project_components.count > 0);
    let observed = result.observed.unwrap();
    assert!(!observed.same_time_grid);
    assert!(observed.periodic_executions_changed);
    assert_eq!(observed.changed_channels.count, 0);
    assert!(observed.uncompared_channels.count > 0);

    fs::write(&b, original).unwrap();
    for root in ["before", "after"] {
        fs::write(
            dir.path().join(root).join("Scripts/Bench.Output.m1scr"),
            "if (Demand > 4.0) { Response = Demand; }",
        )
        .unwrap();
    }
    let result = compare(&a, &b, Some(&scenario()), true).unwrap();
    let observed = result.observed.unwrap();
    assert_eq!(
        observed.uncompared_channels.names.unwrap(),
        ["Root.Bench.Response"]
    );
}

#[test]
fn helper_calls_and_table_lookups_are_potential_dependencies() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = revisions(dir.path());
    for path in [&a, &b] {
        let xml = fs::read_to_string(path).unwrap().replace("</List>",r#"
            <Component Classname="BuiltIn.Table" Name="Root.Bench.Map"><Props Type="f32"/></Component>
            <Component Classname="BuiltIn.FuncUserParam" Name="Root.Bench.Helper" Filename="Helper.m1scr"/>
            </List>"#);
        fs::write(path, xml).unwrap();
        fs::write(
            path.with_file_name("Helper.m1scr"),
            "Out = Map.Lookup(Speed);",
        )
        .unwrap();
        fs::write(
            path.parent().unwrap().join("Scripts/Bench.Input.m1scr"),
            "Demand = Helper();",
        )
        .unwrap();
        fs::write(
            path.with_file_name("parameters.m1cfg"),
            r#"<Configuration><Table Name="Bench.Map">
            <X><Cells Type="f32"><Cell>0</Cell><Cell>100</Cell></Cells></X>
            <Body><Cells Type="f32"><Cell>1</Cell><Cell>11</Cell></Cells></Body>
            </Table></Configuration>"#,
        )
        .unwrap();
    }
    let tune = b.with_file_name("parameters.m1cfg");
    fs::write(
        &tune,
        fs::read_to_string(&tune).unwrap().replace(">11<", ">13<"),
    )
    .unwrap();
    let result = compare(&a, &b, None, true).unwrap();
    assert_eq!(result.edits.calibration.tables.modified, 1);
    assert_eq!(
        result.potential_dependents.scripts.names.unwrap(),
        [
            "Helper.m1scr",
            "Scripts/Bench.Input.m1scr",
            "Scripts/Bench.Output.m1scr"
        ]
    );
}

#[test]
fn observed_can_compares_wire_content_independently_of_source_position() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = revisions(dir.path());
    let tx = "CanComms.Init(0, 500); local h = CanComms.TxOpen(true); CanComms.TxInitialise(h, 1); CanComms.SetUnsignedInteger(h, 0, 8, 86); CanComms.TxStandard(h, 0, 400);";
    let name = "Scripts/Bench.Input.m1scr";
    let candidate = dir.path().join("after").join(name);
    fs::write(dir.path().join("before").join(name), tx).unwrap();
    fs::write(&candidate, format!("// comment\n{tx}")).unwrap();
    let run: ScenarioInput = serde_json::from_value(
        json!({"mode":"function", "target":"Bench.Input", "duration_s":0.01, "base_rate_hz":100}),
    )
    .unwrap();
    let result = compare(&a, &b, Some(&run), false).unwrap();
    assert!(!result.observed.unwrap().can_transfers_changed);
    fs::write(&candidate, tx.replace("86", "87")).unwrap();
    let result = compare(&a, &b, Some(&run), false).unwrap();
    assert!(result.observed.unwrap().can_transfers_changed);
}

#[test]
fn additions_and_removals_do_not_leak_absolute_paths_or_nested_edits() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = revisions(dir.path());
    common::controller(&dir.path().join("after/embedded"));
    fs::write(a.with_file_name("Removed.m1scr"), "Out = 0;").unwrap();
    fs::write(b.with_file_name("Added.m1scr"), "Out = 1;").unwrap();
    let result = compare(&a, &b, None, true).unwrap();
    assert!(
        !serde_json::to_string(&result)
            .unwrap()
            .contains(&dir.path().display().to_string())
    );
    assert_eq!(result.edits.scripts.added.names.unwrap(), ["Added.m1scr"]);
    assert_eq!(
        result.edits.scripts.removed.names.unwrap(),
        ["Removed.m1scr"]
    );
    assert_eq!(result.edits.scripts.modified.count, 0);
    let error = compare(&a, &b.with_file_name("Private.m1prj"), None, true).unwrap_err();
    assert!(error.contains("candidate") && !error.contains("Private"));
}

#[test]
fn project_comparisons_share_one_script_budget() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = revisions(dir.path());
    // Each revision fits separately. Together they must fail before parsing
    // any of the candidate's script bodies.
    for n in 0..m1_mcp::limits::MAX_PROJECT_SCRIPTS - 3 {
        fs::write(b.with_file_name(format!("Extra{n}.m1scr")), "if (").unwrap();
    }
    let error = compare(&a, &b, None, false).unwrap_err();
    assert!(error.contains("script per-request limit"), "{error}");
}
