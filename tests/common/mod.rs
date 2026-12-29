//! Synthetic two-rate controller. No device, capture or external data required.

use std::fs;
use std::path::{Path, PathBuf};

pub fn controller(root: &Path) -> PathBuf {
    fs::create_dir_all(root.join("Scripts")).unwrap();
    let project = root.join("Project.m1prj");
    fs::write(
        &project,
        r#"<MoTeCM1BuildSession>
<Project Name="PrivateBench"><ComponentStream><List>
<Component Classname="BuiltIn.GroupCompound" Name="Root.Events"/>
<Component Classname="BuiltIn.EventKernel" Name="Root.Events.On 100Hz"/>
<Component Classname="BuiltIn.EventKernel" Name="Root.Events.On 50Hz"/>
<Component Classname="BuiltIn.GroupCompound" Name="Root.Bench"/>
<Component Classname="BuiltIn.Channel" Name="Root.Bench.Speed"><Props Type="f32"/></Component>
<Component Classname="BuiltIn.Channel" Name="Root.Bench.Demand"><Props Type="f32"/></Component>
<Component Classname="BuiltIn.Channel" Name="Root.Bench.Response"><Props Type="f32"/></Component>
<Component Classname="BuiltIn.Parameter" Name="Root.Bench.Gain"><Props Type="f32"/></Component>
<Component Classname="BuiltIn.FuncUser" Name="Root.Bench.Input" Filename="Bench.Input.m1scr">
<Props SelectedTrigger="Root.Events.On 100Hz"/></Component>
<Component Classname="BuiltIn.FuncUser" Name="Root.Bench.Output" Filename="Bench.Output.m1scr">
<Props SelectedTrigger="Root.Events.On 50Hz"/></Component>
</List></ComponentStream></Project></MoTeCM1BuildSession>"#,
    )
    .unwrap();
    fs::write(root.join("parameters.m1cfg"), r#"<Configuration><Parameter Name="Bench.Gain"><Cell Type="f32">2.5</Cell></Parameter></Configuration>"#).unwrap();
    fs::write(
        root.join("Scripts/Bench.Input.m1scr"),
        "Demand = Speed * Gain;",
    )
    .unwrap();
    fs::write(
        root.join("Scripts/Bench.Output.m1scr"),
        "Response = Demand + 1.0;",
    )
    .unwrap();
    project
}
