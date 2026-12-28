use std::fs;
use std::path::{Path, PathBuf};

use m1_mcp::calibration::{ChangeKind, compare};

fn export(root: &Path, name: &str, entries: &str) -> PathBuf {
    let path = root.join(name).with_extension("m1cfg");
    fs::write(
        &path,
        format!("<Configuration><Group>{entries}</Group></Configuration>"),
    )
    .unwrap();
    path
}

#[test]
fn scalar_diffs_compare_m1_values_and_disclose_only_requested_parameters() {
    let temp = tempfile::tempdir().unwrap();
    let before = export(
        temp.path(),
        "baseline",
        r#"
        <Parameter Name="Demo.Gain"><Cell Type="f32" Unit="rpm">1.250</Cell></Parameter>
        <Parameter Name="Demo.Bus"><Cell Type="u32">0xff</Cell></Parameter>
        <Parameter Name="Demo.Mode"><Cell Type="enum">PrivateTrack</Cell></Parameter>
        <Parameter Name="Demo.Enabled"><Cell Type="bool">false</Cell></Parameter>
        <Parameter Name="Demo.Removed"><Cell Type="f32">3</Cell></Parameter>"#,
    );
    let after = export(
        temp.path(),
        "candidate",
        r#"
        <Parameter Name="Root.Demo.Bus"><Cell Type="u32">255</Cell></Parameter>
        <Parameter Name="Demo.Gain"><Cell Type="f32" Unit="%">1.25</Cell></Parameter>
        <Parameter Name="Demo.Mode"><Cell Type="enum">PrivateRoad</Cell></Parameter>
        <Parameter Name="Demo.Enabled"><Cell Type="bool">true</Cell></Parameter>
        <Parameter Name="Demo.Added"><Cell Type="FixedPoint7dps">2.1234567</Cell></Parameter>"#,
    );
    let summary = compare(&before, &after, false, &[]).unwrap();
    let text = serde_json::to_string(&summary).unwrap();
    assert!(!text.contains("Demo") && !text.contains("Private") && !text.contains("2.1234567"));
    let changes = summary.parameters;
    assert_eq!(
        (changes.added, changes.removed, changes.modified),
        (1, 1, 3)
    );
    assert!(changes.details.is_none());
    let report = compare(
        &before,
        &after,
        true,
        &["Demo.Gain".into(), "Root.Demo.Added".into()],
    )
    .unwrap();
    assert!(!serde_json::to_string(&report).unwrap().contains("Private"));
    let details = report.parameters.details.unwrap();
    assert!(
        details
            .iter()
            .any(|v| v.path == "Root.Demo.Gain" && v.metadata_changed)
    );
    assert!(
        details
            .iter()
            .any(|v| v.path == "Root.Demo.Removed" && v.change == ChangeKind::Removed)
    );
    assert!(!details.iter().any(|v| v.path.ends_with(".Bus")));
    let gain = &report.selected_values["Root.Demo.Gain"];
    assert_eq!(gain.before.as_ref().unwrap().unit, "rpm");
    assert_eq!(gain.after.as_ref().unwrap().unit, "%");
    let added = &report.selected_values["Root.Demo.Added"];
    assert!(added.before.is_none());
    assert_eq!(added.after.as_ref().unwrap().value, 2.1234567);
    assert!(compare(&before, &after, false, &["Missing".into()]).is_err());
}

#[test]
fn table_sites_are_compared_in_coordinate_order_and_changed_axes_are_distinct() {
    let tmp = tempfile::tempdir().unwrap();
    let table = r#"<Table Name="Bench.Curve">
        <X><Cells Type="f32" Unit="rpm"><Cell Site="0,0,0">0</Cell><Cell Site="1,0,0">100</Cell></Cells></X>
        <Body><Cells Type="f32"><Cell Site="0,0,0">7</Cell><Cell Site="1,0,0">11</Cell></Cells></Body>
        </Table>"#;
    let before = export(tmp.path(), "before", table);
    let reordered = table.replace(
        r#"<Cell Site="0,0,0">7</Cell><Cell Site="1,0,0">11</Cell>"#,
        r#"<Cell Site="1,0,0">11</Cell><Cell Site="0,0,0">7</Cell>"#,
    );
    let after = export(tmp.path(), "after", &reordered);
    assert_eq!(
        compare(&before, &after, true, &[]).unwrap().tables.modified,
        0
    );
    let after = export(tmp.path(), "after", &reordered.replace(">11<", ">15<"));
    let details = compare(&before, &after, true, &[])
        .unwrap()
        .tables
        .details
        .unwrap();
    assert_eq!(details[0].changed_body_cells, Some(1));
    assert_eq!(details[0].axes_changed, Some(false));
    let after = export(tmp.path(), "after", &table.replace(">100<", ">150<"));
    let details = compare(&before, &after, true, &[])
        .unwrap()
        .tables
        .details
        .unwrap();
    assert_eq!(details[0].axes_changed, Some(true));
    assert_eq!(details[0].changed_body_cells, None);
    assert!(compare(&before, &after, false, &["Bench.Curve".into()]).is_err());
}

#[test]
fn malformed_or_ambiguous_tunes_are_rejected_with_private_errors() {
    let dir = tempfile::tempdir().unwrap();
    let before = export(dir.path(), "before", "");
    for body in [
        r#"<Parameter Name="PrivateGain"><Cell Type="f32">bad</Cell></Parameter>"#,
        r#"<Parameter Name="PrivateGain"><Cell>1</Cell></Parameter><Parameter Name="Root.PrivateGain"><Cell>2</Cell></Parameter>"#,
        r#"<Parameter Name="PrivateGain"><Cell>1</Cell><Cell>2</Cell></Parameter>"#,
        r#"<Table Name="PrivateGain"><Body/></Table>"#,
        r#"<PrivateGain"#,
    ] {
        let after = export(dir.path(), "PrivateTune", body);
        let error = compare(&before, &after, true, &[]).unwrap_err();
        assert!(!error.contains("Private") && !error.contains(&dir.path().display().to_string()));
    }
    let other = dir.path().join("PrivateTune.xml");
    fs::write(&other, "<Configuration/>").unwrap();
    assert!(compare(&before, &other, true, &[]).is_err());
    #[cfg(unix)]
    {
        let link = dir.path().join("linked.m1cfg");
        std::os::unix::fs::symlink(&before, &link).unwrap();
        assert!(compare(&before, &link, true, &[]).is_err());
    }
}
