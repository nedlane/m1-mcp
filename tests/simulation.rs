mod common;

use std::fs;

use m1_mcp::simulation::{ScenarioInput, coverage, simulate};
use serde_json::json;

const SCENARIO: &str = r#"mode = "whole-project"
duration_s = 0.03
[[inputs]]
channel = "Root.Bench.Speed"
series = [[0.0, 3.0], [0.02, 5.0]]
"#;

#[test]
fn redacted_runs_keep_values_private_and_allow_selected_results() {
    let dir = tempfile::tempdir().unwrap();
    let project = common::controller(dir.path());
    let scenario = ScenarioInput::Toml(SCENARIO.into());
    let summary = simulate(&project, &scenario, &[]).unwrap();
    assert_eq!(summary.run.ticks, 3);
    assert_eq!(summary.run.periodic_executions, Some(5));
    assert_eq!(summary.run.defaulted_inputs, 0);
    assert_eq!(summary.project.scripts, 2);
    assert!(summary.project.configuration_loaded);
    let serialized = serde_json::to_string(&summary).unwrap();
    for private in [
        "Bench",
        "13.5",
        "2.5",
        "m1scr",
        &dir.path().display().to_string(),
    ] {
        assert!(!serialized.contains(private), "{serialized}");
    }
    let selected = simulate(&project, &scenario, &["Root.Bench.Response".into()]).unwrap();
    assert_eq!(selected.outputs.len(), 1);
    assert_eq!(selected.outputs[0].last_value, 13.5);
    assert_eq!(selected.outputs[0].samples, 3);
    assert!(!selected.outputs[0].external);
    assert!(simulate(&project, &scenario, &["PrivateUnknown".into()]).is_err());
}

#[test]
fn simulation_and_project_checks_prefer_the_exact_parameters_filename() {
    use m1_mcp::loader::{ConfigurationLoad, load_project_full};

    let dir = tempfile::tempdir().unwrap();
    let project = common::controller(dir.path());
    let canonical = dir.path().join("parameters.m1cfg");
    let other_tune = fs::read_to_string(&canonical)
        .unwrap()
        .replace("2.5", "4.0");
    fs::write(dir.path().join("backup.m1cfg"), &other_tune).unwrap();
    let variant = dir.path().join("PARAMETERS.M1CFG");
    // On case-insensitive volumes this path already names the canonical file.
    if !variant.exists() {
        fs::write(variant, other_tune).unwrap();
    }
    assert_eq!(
        load_project_full(&project).unwrap().report.configuration,
        ConfigurationLoad::Loaded {
            path: canonical.display().to_string()
        }
    );
    let scenario = ScenarioInput::Toml(SCENARIO.into());
    let result = simulate(&project, &scenario, &["Root.Bench.Response".into()]).unwrap();
    assert_eq!(result.outputs[0].last_value, 13.5);
}

#[test]
fn json_function_and_cone_runs_accept_scoped_and_absolute_inputs() {
    let dir = tempfile::tempdir().unwrap();
    let project = common::controller(dir.path());
    for (mode, target, input, output, expected) in [
        (
            "function",
            "Bench.Input",
            "Speed",
            "Root.Bench.Demand",
            10.0,
        ),
        (
            "cone",
            "Root.Bench.Response",
            "Root.Bench.Speed",
            "Root.Bench.Response",
            11.0,
        ),
    ] {
        let scenario = serde_json::from_value(json!({
            "mode":mode,"target":target,"duration_s":0.02,"base_rate_hz":100,
            "inputs":[{"channel":input,"const":4.0}]
        }))
        .unwrap();
        let result = simulate(&project, &scenario, &[output.to_string()]).unwrap();
        assert_eq!(result.run.ticks, 2);
        assert_eq!(result.run.periodic_executions, None);
        assert_eq!(result.outputs[0].last_value, expected);
    }
}

#[test]
fn every_mode_rejects_unresolved_or_duplicate_targets_within_each_layer() {
    let dir = tempfile::tempdir().unwrap();
    let project = common::controller(dir.path());
    for (mode, target) in [
        ("function", Some("Bench.Input")),
        ("function", Some("Bench.Input.m1scr")),
        ("function", Some("Root.Bench.Input")),
        ("whole-project", None),
        ("cone", Some("Root.Bench.Response")),
    ] {
        let base = json!({
            "mode":mode,"target":target,"duration_s":0.02,"base_rate_hz":100,
            "initial_state":[{"channel":"Root.Bench.Speed","value":1.0}],
            "inputs":[{"channel":"Speed","const":4.0}],
            "overrides":[{"channel":"Bench.Speed","const":6.0}]
        });
        let scenario = serde_json::from_value(base.clone()).unwrap();
        let result = simulate(&project, &scenario, &["Root.Bench.Demand".into()]).unwrap();
        assert_eq!(result.outputs[0].last_value, 15.0);
        for layer in ["inputs", "overrides", "initial_state"] {
            for name in [
                "This.Speed",
                "Root.Bench.PrivateUnknown",
                "Root.Bench.Input",
            ] {
                let mut body = base.clone();
                let mut second = body[layer][0].clone();
                second["channel"] = json!(name);
                body[layer].as_array_mut().unwrap().push(second);
                let bad = serde_json::from_value(body).unwrap();
                let err = simulate(&project, &bad, &[]).unwrap_err();
                assert!(err.contains(layer), "{err}");
                assert!(!err.contains("Bench") && !err.contains("PrivateUnknown"));
                assert_eq!(err.contains("duplicate"), name == "This.Speed");
            }
        }
    }
}

#[test]
fn cone_inputs_use_the_first_producers_scope() {
    let dir = tempfile::tempdir().unwrap();
    let project = common::controller(dir.path());
    let xml = fs::read_to_string(&project).unwrap()
        .replace("Root.Bench.Output", "Root.Render.Output")
        .replace("Root.Bench.Response", "Root.Render.Response")
        .replace("</List>", r#"<Component Classname="BuiltIn.GroupCompound" Name="Root.Render"/>
            <Component Classname="BuiltIn.Channel" Name="Root.Render.Speed"><Props Type="f32"/></Component></List>"#);
    fs::write(&project, xml).unwrap();
    fs::write(
        dir.path().join("Scripts/Bench.Output.m1scr"),
        "Response = Root.Bench.Demand + 1.0;",
    )
    .unwrap();
    let scenario = serde_json::from_value(json!({
        "mode":"cone","target":"Root.Render.Response","duration_s":0.02,"base_rate_hz":100,
        "inputs":[{"channel":"Speed","const":4.0},{"channel":"Root.Render.Speed","const":8.0}]
    }))
    .unwrap();
    let result = simulate(&project, &scenario, &["Root.Render.Response".into()]).unwrap();
    assert_eq!(result.outputs[0].last_value, 11.0);
}

#[test]
fn duplicate_calibration_names_and_root_aliases_fail_before_execution() {
    let dir = tempfile::tempdir().unwrap();
    let project = common::controller(dir.path());
    let scenario = ScenarioInput::Toml(SCENARIO.into());
    for alias in ["Bench.Gain", "Root.Bench.Gain"] {
        let xml = format!(
            r#"<Configuration>
            <Parameter Name="Bench.Gain"><Cell Type="f32">2.5</Cell></Parameter>
            <Parameter Name="{alias}"><Cell Type="f32">37.25</Cell></Parameter>
            </Configuration>"#
        );
        fs::write(dir.path().join("parameters.m1cfg"), xml).unwrap();
        for error in [
            simulate(&project, &scenario, &[]).unwrap_err(),
            coverage(&project, false).unwrap_err(),
        ] {
            assert!(error.contains("unique"), "{error}");
            assert!(!error.contains("Bench") && !error.contains("37.25"));
            assert!(!error.contains(&dir.path().display().to_string()));
        }
    }
}

#[test]
fn static_coverage_exposes_assumptions_without_executing_anything() {
    let dir = tempfile::tempdir().unwrap();
    let project = common::controller(dir.path());
    fs::write(
        dir.path().join("Scripts/Bench.Output.m1scr"),
        "Response = PrivateVendor.Unknown(Demand);",
    )
    .unwrap();
    let report = coverage(&project, false).unwrap();
    assert_eq!(report.unsupported.count, 1);
    assert_eq!(report.periodic.count, 2);
    assert!(report.periodic.names.is_none());
    assert!(
        !serde_json::to_string(&report)
            .unwrap()
            .contains("PrivateVendor")
    );
    let report = coverage(&project, true).unwrap();
    assert!(
        report
            .periodic
            .names
            .unwrap()
            .contains(&"Root.Bench.Input".into())
    );
    assert!(
        report
            .unsupported
            .names
            .unwrap()
            .iter()
            .any(|n| n.contains("Unknown"))
    );
}

#[test]
fn nested_and_mixed_case_inputs_do_not_change_the_selected_model() {
    let dir = tempfile::tempdir().unwrap();
    let project = common::controller(dir.path());
    let nested = dir.path().join("archive");
    common::controller(&nested);
    fs::write(nested.join("bad.m1dbc"), "<invalid").unwrap();
    fs::write(nested.join("Scripts/Bench.Input.m1scr"), "if (").unwrap();
    fs::rename(
        dir.path().join("Scripts/Bench.Output.m1scr"),
        dir.path().join("Scripts/bench.output.M1SCR"),
    )
    .unwrap();
    let xml = fs::read_to_string(&project)
        .unwrap()
        .replace("Input.m1scr", "Input.M1SCR");
    fs::write(&project, &xml).unwrap();
    let result = simulate(
        &project,
        &ScenarioInput::Toml(SCENARIO.into()),
        &["Root.Bench.Response".into()],
    )
    .unwrap();
    assert_eq!(result.outputs[0].last_value, 13.5);
    assert_eq!(result.project.nested_projects, 1);
    assert_eq!(result.project.scripts, 2);
    assert_eq!(fs::read_to_string(project).unwrap(), xml);
}

#[test]
fn bad_scenarios_or_private_inputs_produce_safe_errors() {
    let dir = tempfile::tempdir().unwrap();
    let project = common::controller(dir.path());
    let private = "PrivateNeverPrint";
    for text in [
        format!("not-toml = {private}"),
        format!("{SCENARIO}\nmispeled = '{private}'"),
        format!("mode = 'function'\ntarget = '{private}'\nduration_s = 0.1\nbase_rate_hz = 100"),
        format!("mode = 'whole-project'\nduration_s = 0.1\nscenario_path = '{private}'"),
        "mode = 'whole-project'\nduration_s = 0.1".to_string(),
        "a".repeat(m1_mcp::limits::MAX_REQUEST_SOURCE_BYTES as usize + 1),
    ] {
        let err = simulate(&project, &ScenarioInput::Toml(text), &[]).unwrap_err();
        assert!(!err.contains(private) && !err.contains("Bench"), "{err}");
        assert!(!err.contains(&dir.path().display().to_string()));
    }
    for path in [
        dir.path().join("PrivateNeverPrint.m1prj"),
        dir.path().join("parameters.m1cfg"),
    ] {
        let error = coverage(&path, true).unwrap_err();
        assert!(!error.contains(private));
        assert!(!error.contains(&dir.path().display().to_string()));
    }
    fs::write(dir.path().join("parameters.m1cfg"), "<PrivateNeverPrint>").unwrap();
    let err = coverage(&project, false).unwrap_err();
    assert!(!err.contains(private) && !err.contains(&dir.path().display().to_string()));
}

#[cfg(unix)]
#[test]
fn evaluator_never_follows_links_in_the_client_tree() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let top = dir.path().join("top");
    let project = common::controller(&top);
    let private = dir.path().join("private");
    common::controller(&private);
    fs::write(private.join("bad.m1scr"), "if (").unwrap();
    symlink(&private, top.join("linked")).unwrap();
    symlink(private.join("bad.m1scr"), top.join("bad.m1scr")).unwrap();
    assert_eq!(coverage(&project, false).unwrap().project.skipped_links, 2);
    symlink(private.join("Project.m1prj"), top.join("linked.m1prj")).unwrap();
    assert!(coverage(&top.join("linked.m1prj"), false).is_err());
}

#[test]
fn newer_virtual_hardware_is_rejected_before_the_released_parser_can_ignore_it() {
    let dir = tempfile::tempdir().unwrap();
    let project = common::controller(dir.path());
    for feature in ["buses", "sensors", "actuators", "serial_devices"] {
        let scenario = ScenarioInput::Toml(format!("{SCENARIO}\n[[simulation.{feature}]]\n"));
        let error = simulate(&project, &scenario, &[]).unwrap_err();
        assert!(error.contains("[simulation]"), "{error}");
    }
}

#[test]
fn linked_or_absent_declared_scripts_cannot_turn_into_empty_coverage() {
    let dir = tempfile::tempdir().unwrap();
    let project = common::controller(dir.path());
    fs::remove_file(dir.path().join("Scripts/Bench.Output.m1scr")).unwrap();
    let error = coverage(&project, true).unwrap_err();
    assert!(error.contains("missing") && !error.contains("Bench"));
}

#[test]
fn script_budget_and_file_limits_apply_to_private_evaluator_inputs() {
    let dir = tempfile::tempdir().unwrap();
    let project = common::controller(dir.path());
    let large = dir.path().join("PrivateLarge.m1scr");
    fs::File::create(&large)
        .unwrap()
        .set_len(m1_workspace::MAX_TEXT_FILE_BYTES + 1)
        .unwrap();
    let error = coverage(&project, false).unwrap_err();
    assert!(error.contains("64 MiB") && !error.contains("PrivateLarge"));
    for n in 0..m1_mcp::limits::MAX_PROJECT_SCRIPTS {
        fs::write(dir.path().join(format!("Extra{n}.m1scr")), "").unwrap();
    }
    let error = coverage(&project, false).unwrap_err();
    assert!(error.contains("script per-request limit"), "{error}");
}

#[test]
fn virtual_can_and_serial_transfer_counts_never_return_payloads() {
    let dir = tempfile::tempdir().unwrap();
    let project = common::controller(dir.path());
    fs::write(
        dir.path().join("Scripts/Bench.Input.m1scr"),
        r#"
CanComms.Init(0, 500);
local tx = CanComms.TxOpen(true);
CanComms.TxInitialise(tx, 1);
CanComms.SetUnsignedInteger(tx, 0, 8, 77);
CanComms.TxStandard(tx, 0, 1234);
Serial.PortInit(0, 115200, 0);
local h = Serial.GetHandle(true);
Serial.Receive(h, 0);
"#,
    )
    .unwrap();
    let scenario = serde_json::from_value(json!({"mode":"function","target":"Bench.Input","duration_s":0.01,"base_rate_hz":100,"serial":{"rx":[{"port":0,"time_s":0,"bytes":[222,173,190,239]}]}})).unwrap();
    let result = simulate(&project, &scenario, &[]).unwrap();
    assert_eq!(result.run.can_tx, 1);
    assert_eq!(result.run.serial_rx, 1);
    let body = serde_json::to_string(&result).unwrap();
    assert!(!body.contains("1234") && !body.contains("222,173"));
}
