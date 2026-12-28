//! Black-box MCP contract tests over the compiled stdio server.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Value, json};

mod common;

const RESPONSE_TIMEOUT: Duration = Duration::from_secs(30);

struct StdioClient {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: Receiver<Result<String, String>>,
    stdout_thread: JoinHandle<()>,
    stderr_thread: JoinHandle<String>,
}

impl StdioClient {
    fn start(log_filter: &str) -> Self {
        Self::start_with_tick_setting(log_filter, None)
    }

    fn start_with_tick_setting(log_filter: &str, ticks: Option<&str>) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_m1-mcp"));
        command.env_remove("M1_MCP_MAX_SIMULATION_TICKS");
        if let Some(ticks) = ticks {
            command.env("M1_MCP_MAX_SIMULATION_TICKS", ticks);
        }
        let mut child = command
            .env("RUST_LOG", log_filter)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start m1-mcp");
        let stdin = child.stdin.take().expect("child stdin");
        let stdout = child.stdout.take().expect("child stdout");
        let stderr = child.stderr.take().expect("child stderr");
        let (tx, rx) = mpsc::channel();
        let stdout_thread = std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let item = line.map_err(|error| error.to_string());
                if tx.send(item).is_err() {
                    return;
                }
            }
        });
        let stderr_thread = std::thread::spawn(move || {
            let mut output = String::new();
            BufReader::new(stderr)
                .read_to_string(&mut output)
                .expect("read server stderr");
            output
        });
        Self {
            child,
            stdin: Some(stdin),
            stdout: rx,
            stdout_thread,
            stderr_thread,
        }
    }

    fn send(&mut self, message: Value) {
        let stdin = self.stdin.as_mut().expect("server stdin remains open");
        serde_json::to_writer(&mut *stdin, &message).expect("write request");
        stdin.write_all(b"\n").expect("terminate request");
        stdin.flush().expect("flush request");
    }

    fn request(&mut self, id: u64, method: &str, params: Value) -> Value {
        self.send(json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }));
        let deadline = Instant::now() + RESPONSE_TIMEOUT;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let line = self
                .stdout
                .recv_timeout(remaining)
                .unwrap_or_else(|error| panic!("response {id} timed out: {error}"))
                .unwrap_or_else(|error| panic!("read response {id}: {error}"));
            let frame: Value = serde_json::from_str(&line)
                .unwrap_or_else(|error| panic!("non-JSON stdout frame `{line}`: {error}"));
            assert_eq!(frame["jsonrpc"], "2.0", "invalid stdout frame: {frame}");
            if frame.get("id") == Some(&json!(id)) {
                return frame;
            }
        }
    }

    fn initialize(&mut self) {
        let response = self.request(
            1,
            "initialize",
            json!({
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "m1-mcp-contract", "version": "1"},
            }),
        );
        assert_eq!(response["result"]["serverInfo"]["name"], "m1-mcp");
        self.send(json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized",
        }));
    }

    fn call(&mut self, id: u64, name: &str, arguments: Value) -> Value {
        self.request(
            id,
            "tools/call",
            json!({"name": name, "arguments": arguments}),
        )
    }

    fn finish(mut self) -> String {
        drop(self.stdin.take());
        let deadline = Instant::now() + RESPONSE_TIMEOUT;
        let status = loop {
            if let Some(status) = self.child.try_wait().expect("poll m1-mcp") {
                break status;
            }
            if Instant::now() >= deadline {
                self.child.kill().expect("kill hung m1-mcp");
                panic!("m1-mcp did not exit after stdin closed");
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(status.success(), "m1-mcp exited with {status}");
        self.stdout_thread.join().expect("stdout reader joins");
        for line in self.stdout.try_iter() {
            let line = line.expect("read trailing stdout");
            serde_json::from_str::<Value>(&line)
                .unwrap_or_else(|error| panic!("non-JSON trailing stdout `{line}`: {error}"));
        }
        self.stderr_thread.join().expect("stderr reader joins")
    }
}

fn structured(response: &Value) -> Value {
    assert_eq!(
        response["result"]["isError"], false,
        "tool failed: {response}"
    );
    response["result"]["structuredContent"]
        .as_object()
        .unwrap_or_else(|| panic!("missing structured result: {response}"));
    response["result"]["structuredContent"].clone()
}

fn write_project_fixture(dir: &Path) -> PathBuf {
    let project = dir.join("Project.m1prj");
    std::fs::write(
        &project,
        r#"<?xml version="1.0"?>
<MoTeCM1BuildSession><Project Name="Protocol" TargetHardware="ecu120">
<ComponentStream><List>
<Component Classname="BuiltIn.GroupCompound" Name="Root.Test"/>
<Component Classname="BuiltIn.FuncUser" Filename="Test.Update.m1scr" Name="Root.Test.Update"/>
</List></ComponentStream></Project></MoTeCM1BuildSession>
"#,
    )
    .unwrap();
    std::fs::write(dir.join("Test.Update.m1scr"), "DBC.Good.Init(1);\n").unwrap();
    std::fs::write(
        dir.join("Good.m1dbc"),
        r#"<?xml version="1.0"?>
<DBC><ComponentStream><List>
<Component Classname="BuiltIn.CAN.DBC" Name="Good"/>
<Component Classname="BuiltIn.CAN.Message" Name="Good.Status">
<Props CANId="100" DLC="8" Transmit="RX"/>
</Component>
</List></ComponentStream></DBC>
"#,
    )
    .unwrap();
    project
}

#[test]
fn stdio_protocol_exposes_tools_errors_and_clean_shutdown() {
    let dir = tempfile::tempdir().unwrap();
    let project = write_project_fixture(dir.path());
    let mut client = StdioClient::start("debug");
    client.initialize();

    let listed = client.request(2, "tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().expect("tools array");
    let mut names = tools
        .iter()
        .map(|tool| tool["name"].as_str().expect("tool name"))
        .collect::<Vec<_>>();
    names.sort_unstable();
    assert_eq!(
        names,
        vec![
            "m1_can",
            "m1_change_impact",
            "m1_check_project",
            "m1_compare_calibration",
            "m1_completeness",
            "m1_doc_lookup",
            "m1_doc_search",
            "m1_eval_coverage",
            "m1_format",
            "m1_lint",
            "m1_lint_rule",
            "m1_simulate",
            "m1_symbols",
            "m1_typecheck",
        ]
    );
    for tool in tools {
        assert_eq!(tool["inputSchema"]["type"], "object", "{tool}");
        assert_eq!(tool["outputSchema"]["type"], "object", "{tool}");
        if matches!(
            tool["name"].as_str(),
            Some(
                "m1_simulate" | "m1_eval_coverage" | "m1_compare_calibration" | "m1_change_impact"
            )
        ) {
            assert_eq!(tool["annotations"]["readOnlyHint"], true);
            assert_eq!(tool["annotations"]["destructiveHint"], false);
            assert_eq!(tool["annotations"]["openWorldHint"], false);
        }
    }

    let docs = structured(&client.call(3, "m1_doc_search", json!({"query": "Absolute"})));
    assert!(docs["count"].as_u64().is_some_and(|count| count > 0));
    let analysis =
        structured(&client.call(4, "m1_typecheck", json!({"source": "local value = 1;\n"})));
    assert!(analysis["diagnostics"].is_array());
    let symbols = structured(&client.call(
        5,
        "m1_symbols",
        json!({"project": project.display().to_string()}),
    ));
    assert!(symbols["total"].as_u64().is_some_and(|total| total > 0));
    let can = structured(&client.call(
        6,
        "m1_can",
        json!({"project": project.display().to_string()}),
    ));
    assert_eq!(can["modules"][0]["name"], "Good");

    let missing = client.call(7, "m1_typecheck", json!({}));
    assert_eq!(missing["error"]["code"], -32602);
    assert!(
        missing["error"]["message"]
            .as_str()
            .unwrap()
            .contains("either")
    );
    let exclusive = client.call(
        8,
        "m1_typecheck",
        json!({"source": "A = 1;\n", "path": "A.m1scr"}),
    );
    assert_eq!(exclusive["error"]["code"], -32602);
    assert!(
        exclusive["error"]["message"]
            .as_str()
            .unwrap()
            .contains("exactly one")
    );

    let stderr = client.finish();
    assert!(
        stderr.contains("starting m1-mcp"),
        "logging missing: {stderr}"
    );
}

fn find_project(start: &Path) -> Option<PathBuf> {
    if start.is_file()
        && start
            .file_name()
            .is_some_and(|name| name == "Project.m1prj")
    {
        return Some(start.to_path_buf());
    }
    start
        .ancestors()
        .map(|dir| dir.join("Project.m1prj"))
        .find(|path| path.is_file())
}

fn snapshot_tree(root: &Path) -> BTreeMap<PathBuf, (u64, Option<SystemTime>)> {
    fn visit(path: &Path, snapshot: &mut BTreeMap<PathBuf, (u64, Option<SystemTime>)>) {
        let Ok(entries) = std::fs::read_dir(path) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                visit(&path, snapshot);
            } else if let Ok(metadata) = entry.metadata() {
                snapshot.insert(path, (metadata.len(), metadata.modified().ok()));
            }
        }
    }
    let mut snapshot = BTreeMap::new();
    visit(root, &mut snapshot);
    snapshot
}

#[test]
fn optional_corpus_smoke_is_read_only_across_project_tools() {
    let Some(corpus) = std::env::var_os("M1_CORPUS_PATH").map(PathBuf::from) else {
        eprintln!("M1_CORPUS_PATH not set; skipping read-only MCP corpus smoke test");
        return;
    };
    let project = std::env::var_os("M1_PROJECT")
        .map(PathBuf::from)
        .or_else(|| find_project(&corpus))
        .unwrap_or_else(|| panic!("no Project.m1prj above {}", corpus.display()));
    let root = project.parent().expect("project directory");
    let source = m1_workspace::find_scripts(&corpus)
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("no scripts under {}", corpus.display()));
    let before = snapshot_tree(root);

    let mut client = StdioClient::start("off");
    client.initialize();
    structured(&client.call(
        2,
        "m1_symbols",
        json!({"project": project.display().to_string(), "limit": 1}),
    ));
    structured(&client.call(
        3,
        "m1_typecheck",
        json!({
            "path": source.display().to_string(),
            "project": project.display().to_string(),
        }),
    ));
    structured(&client.call(
        4,
        "m1_can",
        json!({"project": project.display().to_string(), "limit": 1}),
    ));
    client.finish();

    assert_eq!(
        snapshot_tree(root),
        before,
        "MCP corpus calls changed files"
    );
}

#[test]
fn simulations_are_read_only_and_standard_errors_do_not_include_private_inputs() {
    let dir = tempfile::tempdir().unwrap();
    let project = common::controller(dir.path());
    let before = snapshot_tree(dir.path());
    let mut client = StdioClient::start("info");
    client.initialize();
    let scenario = json!({"mode":"whole-project","duration_s":0.03,"inputs":[{"channel":"Root.Bench.Speed","const":5.0}]});
    let args = json!({"project":project,"scenario":scenario});
    let response = client.call(2, "m1_simulate", args.clone());
    let result = structured(&response);
    assert_eq!(result["run"]["ticks"], 3);
    assert_eq!(result["outputs"], json!([]));
    assert!(!response.to_string().contains("Bench"));
    assert!(
        !response
            .to_string()
            .contains(&dir.path().display().to_string())
    );
    let caps = structured(&client.call(3, "m1_eval_coverage", json!({"project":project})));
    assert_eq!(caps["periodic"]["count"], 2);
    let mut explicit = args.clone();
    explicit["outputs"] = json!(["Root.Bench.Response"]);
    let selected = structured(&client.call(4, "m1_simulate", explicit));
    assert_eq!(selected["outputs"][0]["last_value"], 13.5);
    let mut invalid = args.clone();
    invalid["scenario"]["simulation"] = json!({"sensors":[{"channel":"PrivateNeverPrint"}]});
    let mut wrong = args;
    wrong["project"] = json!(dir.path().join("PrivateNeverPrint.m1prj"));
    for (id, bad) in [(5, invalid), (6, wrong)] {
        let error = client.call(id, "m1_simulate", bad);
        assert_eq!(error["error"]["code"], -32602);
        assert!(!error.to_string().contains("PrivateNeverPrint"));
        assert!(
            !error
                .to_string()
                .contains(&dir.path().display().to_string())
        );
    }
    assert!(!client.finish().contains("PrivateNeverPrint"));
    assert_eq!(snapshot_tree(dir.path()), before);
}

#[test]
fn optional_deployment_tick_budget_checks_automatic_and_explicit_grids() {
    let dir = tempfile::tempdir().unwrap();
    let project = common::controller(dir.path());
    let mut args = json!({"project":project,"scenario":{"mode":"whole-project","duration_s":0.03,"allow_default_inputs":true}});
    for setting in ["0", "2", "bogus"] {
        let mut client = StdioClient::start_with_tick_setting("info", Some(setting));
        client.initialize();
        for (id, rate) in [(2, 0), (3, 100)] {
            args["scenario"]["base_rate_hz"] = json!(rate);
            let error = client.call(id, "m1_simulate", args.clone());
            assert_eq!(error["error"]["code"], -32602, "{error}");
            assert!(
                error["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("M1_MCP_MAX_SIMULATION_TICKS")
            );
        }
        if setting == "2" {
            let mut equal = args.clone();
            equal["scenario"]["duration_s"] = json!(0.02);
            assert_eq!(
                structured(&client.call(4, "m1_simulate", equal))["run"]["ticks"],
                2
            );
        }
        client.finish();
    }
}

#[test]
fn calibration_comparison_returns_selected_values_only() {
    let dir = tempfile::tempdir().unwrap();
    let before = common::controller(dir.path()).with_file_name("parameters.m1cfg");
    let after = dir.path().join("candidate.m1cfg");
    std::fs::write(
        &after,
        std::fs::read_to_string(&before)
            .unwrap()
            .replace(">2.5<", ">18.75<"),
    )
    .unwrap();
    let initial = snapshot_tree(dir.path());
    let mut client = StdioClient::start("info");
    client.initialize();
    let mut args = json!({"before":before,"after":after});
    let response = client.call(2, "m1_compare_calibration", args.clone());
    assert_eq!(structured(&response)["parameters"]["modified"], 1);
    assert!(!response.to_string().contains("Bench") && !response.to_string().contains("18.75"));
    args["parameters"] = json!(["Bench.Gain"]);
    let result = structured(&client.call(3, "m1_compare_calibration", args));
    assert_eq!(
        result["selected_values"]["Root.Bench.Gain"]["after"]["value"],
        18.75
    );
    client.finish();
    assert_eq!(snapshot_tree(dir.path()), initial);
}

#[test]
fn impact_compares_two_local_models_without_publishing_paths_or_values() {
    let temp = tempfile::tempdir().unwrap();
    let before = common::controller(&temp.path().join("baseline"));
    let after = common::controller(&temp.path().join("candidate"));
    std::fs::write(
        temp.path().join("candidate/Scripts/Bench.Input.m1scr"),
        "Demand = Speed * 23.75;",
    )
    .unwrap();
    let initial = snapshot_tree(temp.path());
    let mut client = StdioClient::start("info");
    client.initialize();
    let args = json!({"before":before,"after":after,"scenario":{
        "mode":"whole-project","duration_s":0.04,"inputs":[{"channel":"Root.Bench.Speed","const":1.0}]
    }});
    let response = client.call(2, "m1_change_impact", args);
    let result = structured(&response);
    assert_eq!(result["edits"]["scripts"]["modified"]["count"], 1);
    assert_eq!(result["potential_dependents"]["scripts"]["count"], 1);
    assert_eq!(result["observed"]["changed_channels"]["count"], 2);
    for secret in ["23.75", "Bench", &temp.path().display().to_string()] {
        assert!(!response.to_string().contains(secret));
    }
    client.finish();
    assert_eq!(snapshot_tree(temp.path()), initial);
}
