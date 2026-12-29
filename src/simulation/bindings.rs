//! The tagged evaluator accepts pass-through inputs and keeps the last
//! duplicate. Check bindings here until a release exposes strict inputs.

use std::collections::{BTreeSet, HashMap};

use m1_eval::{Loaded, RunMode, Scenario, Target, classify};
use m1_typecheck::symbols::SymbolKind;

/// v0.6.2 uses the first scheduled function as the relative-name scope.
fn first_script<'a>(loaded: &'a Loaded, mode: &RunMode) -> Option<&'a str> {
    let by_symbol = |name: &str| {
        loaded.scripts.iter().find(|script| {
            loaded
                .project
                .function_symbol_for_script(&script.name)
                .as_deref()
                == Some(name)
        })
    };
    match mode {
        RunMode::Function(name) => {
            let filename = format!("{name}.m1scr");
            loaded
                .scripts
                .iter()
                .find(|s| s.name == *name)
                .or_else(|| loaded.scripts.iter().find(|s| s.name == filename))
                .or_else(|| by_symbol(name))
                .map(|s| s.name.as_str())
        }
        RunMode::WholeProject => {
            let plan = m1_eval::build_schedule_plan(loaded).ok()?;
            let first = plan.periodic_entries().next()?;
            by_symbol(&first.function).map(|s| s.name.as_str())
        }
        RunMode::Cone(target) => first_in_cone(loaded, target),
    }
}

/// Follow the release's first writer for each upstream channel. The first
/// ready script in filename order wins. A wholly cyclic cone falls back to
/// the first filename in the cone. No other part of the order is needed.
fn first_in_cone<'a>(loaded: &'a Loaded, target: &str) -> Option<&'a str> {
    let Target::Symbol(target) = classify(target, None, None, &loaded.project, &HashMap::new())
    else {
        return None;
    };
    let mut writers = HashMap::new();
    let mut reads = HashMap::new();
    for script in &loaded.scripts {
        let group = loaded.project.group_for_script(&script.name);
        let io = m1_eval::io_sets(script, &loaded.project, group.as_deref());
        for channel in io.writes {
            writers.entry(channel).or_insert(script.name.as_str());
        }
        reads.insert(script.name.as_str(), io.reads);
    }
    let mut pending = vec![*writers.get(&target)?];
    let mut needed = BTreeSet::new();
    let mut ready = BTreeSet::new();
    while let Some(script) = pending.pop() {
        if !needed.insert(script) {
            continue;
        }
        let previous = pending.len();
        pending.extend(
            reads[script]
                .iter()
                .filter_map(|r| writers.get(r).copied())
                .filter(|name| *name != script),
        );
        if pending.len() == previous {
            ready.insert(script);
        }
    }
    ready.first().or_else(|| needed.first()).copied()
}

// Match the value-bearing cases in the release's expr::read_symbol_inner.
fn is_value(loaded: &Loaded, path: &str) -> bool {
    let symbols = loaded.project.symbols();
    let Some(symbol) = symbols.get(path) else {
        return false;
    };
    let typed = symbol.value_type.is_known()
        || symbol.declared_type.as_deref().is_some_and(|ty| {
            ["FixedPoint7dps", "fixed7dps", "string"]
                .iter()
                .any(|t| ty.eq_ignore_ascii_case(t))
        });
    match symbol.kind {
        SymbolKind::Function | SymbolKind::Method => false,
        SymbolKind::Group if symbol.default_value.is_some() => true,
        SymbolKind::Object if typed => true,
        SymbolKind::Table | SymbolKind::Group | SymbolKind::Object => {
            symbols.get(&format!("{path}.Value")).is_some()
        }
        SymbolKind::Reference | SymbolKind::Other => typed,
        SymbolKind::Parameter | SymbolKind::Channel | SymbolKind::Constant => true,
    }
}

/// Keep the ordered paths internal so revision comparisons can detect a
/// scope change without returning any symbol names to the client.
pub(super) fn resolve(loaded: &Loaded, scenario: &Scenario) -> Result<Vec<String>, String> {
    let names = scenario
        .inputs
        .iter()
        .map(|s| ("inputs", &s.channel))
        .chain(scenario.overrides.iter().map(|s| ("overrides", &s.channel)))
        .chain(
            scenario
                .initial_state
                .iter()
                .map(|s| ("initial_state", &s.channel)),
        );
    let script = if names.clone().any(|(_, name)| !name.starts_with("Root.")) {
        first_script(loaded, &scenario.mode)
    } else {
        None
    };
    let group = script.and_then(|s| loaded.project.group_for_script(s));
    let function = script.and_then(|s| loaded.project.function_symbol_for_script(s));
    let mut seen = BTreeSet::new();
    let mut paths = Vec::new();
    for (layer, name) in names {
        let target = classify(
            name,
            group.as_deref(),
            function.as_deref(),
            &loaded.project,
            &HashMap::new(),
        );
        let path = match target {
            Target::Symbol(path) if is_value(loaded, &path) => path,
            _ => {
                return Err(format!(
                    "invalid {layer} target. Use a declared scalar channel or parameter"
                ));
            }
        };
        if !seen.insert((layer, path.clone())) {
            return Err(format!("duplicate {layer} target after resolving aliases"));
        }
        paths.push(path);
    }
    Ok(paths)
}
