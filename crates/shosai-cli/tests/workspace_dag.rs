use std::collections::{BTreeMap, BTreeSet};
use std::process::Command;

#[test]
fn workspace_dependency_dag_matches_architecture_spec() {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let output = Command::new(cargo)
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .output()
        .expect("failed to execute cargo metadata");
    assert!(
        output.status.success(),
        "cargo metadata failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let metadata: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("invalid cargo metadata json");
    let packages = metadata["packages"]
        .as_array()
        .expect("packages must be an array");

    let workspace_names: BTreeSet<String> = packages
        .iter()
        .map(|pkg| {
            pkg["name"]
                .as_str()
                .expect("package name must be string")
                .to_owned()
        })
        .collect();

    let mut actual: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for pkg in packages {
        let name = pkg["name"]
            .as_str()
            .expect("package name must be string")
            .to_owned();
        let deps = pkg["dependencies"]
            .as_array()
            .expect("dependencies must be array")
            .iter()
            .filter(|dep| dep["kind"].is_null())
            .filter_map(|dep| dep["name"].as_str())
            .filter(|dep_name| workspace_names.contains(*dep_name))
            .map(ToOwned::to_owned)
            .collect::<BTreeSet<_>>();
        actual.insert(name, deps);
    }

    let expected: BTreeMap<String, BTreeSet<String>> = BTreeMap::from([
        ("shosai-core".to_owned(), BTreeSet::new()),
        (
            "shosai-store".to_owned(),
            BTreeSet::from(["shosai-core".to_owned()]),
        ),
        (
            "shosai-cli".to_owned(),
            BTreeSet::from(["shosai-core".to_owned(), "shosai-store".to_owned()]),
        ),
    ]);

    assert_eq!(
        actual, expected,
        "workspace internal dependency DAG violated spec §6.1"
    );
}
