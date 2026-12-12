//! The release workflows build the controller with the tester catalogue root in a tester cut and in
//! no other, and ask the release tool, not a file of their own, which plugins commit a cut was made
//! from.
//!
//! The cases read this repository's workflow files and manifests as text, and ask `cargo tree` what
//! the release programs link.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use kr_ipc::testing::started_environment::StartedEnvironment;

#[path = "support/bounded.rs"]
mod bounded_run;
use bounded_run::bounded;

/// How long `cargo tree` may take.
const TREE_BOUND: Duration = Duration::from_secs(300);

/// What `cargo` takes of the test program's environment besides what a started program is given:
/// the search path that holds the toolchain, and where the toolchain and the crates are kept.
const CARGO_ENVIRONMENT: [&str; 5] = [
    "PATH",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "RUSTUP_TOOLCHAIN",
    "RUSTC",
];

/// The feature, in the form a build line gives it: the one of the controller's build step.
const FEATURE: &str = "kr-plugin-catalogue/tester-trust";

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn workflow(name: &str) -> String {
    std::fs::read_to_string(repository().join(".github/workflows").join(name))
        .unwrap_or_else(|error| panic!("{name} cannot be read: {error}"))
}

/// Every workflow file of the repository, with its name.
fn workflows() -> Vec<(String, String)> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(repository().join(".github/workflows")).expect("the workflows") {
        let name = entry
            .expect("an entry")
            .file_name()
            .to_string_lossy()
            .into_owned();
        if name.ends_with(".yml") {
            let text = workflow(&name);
            found.push((name, text));
        }
    }
    found
}

/// Where the feature is set: the one build step of the controller, in the branch for a tester cut.
/// No other workflow line holds it in this form, and in that step it stands alone between the test
/// of the kind and of the program and the end of that branch. The step holds the build's arguments
/// once, in one array that it defines anew at each turn, prints and runs: no second build line.
#[test]
fn the_feature_is_set_in_the_controllers_build_step_of_a_tester_cut_alone() {
    let mut places = Vec::new();
    for (name, text) in workflows() {
        for (number, line) in text.lines().enumerate() {
            if line.contains(FEATURE) {
                places.push((name.clone(), number));
            }
        }
    }
    assert_eq!(places.len(), 1, "the feature is named in {places:?}");
    assert_eq!(places[0].0, "release-tree.yml");

    let text = workflow("release-tree.yml");
    let lines: Vec<&str> = text.lines().collect();
    let at = places[0].1;
    assert_eq!(
        lines[at - 1].trim(),
        r#"if [ "$CUT" = tester ] && [ "$executable" = kr-controller/kr-controller ]; then"#
    );
    assert_eq!(lines[at + 1].trim(), "fi");
    // The build's arguments are defined once, made anew at the start of each turn; the tester
    // branch adds the feature to that array and to nothing else.
    assert_eq!(
        lines[at].trim(),
        "build+=(--features kr-plugin-catalogue/tester-trust)"
    );
    assert_eq!(
        lines[at - 2].trim(),
        r#"build=(cargo build --locked --release --target "$TARGET" -p "${executable%/*}" --bin "${executable#*/}")"#,
        "the one definition of the build's arguments, made anew at each turn"
    );
    assert_eq!(lines[at - 3].trim(), "for executable in $EXECUTABLES; do");
    // The turn prints the array that it then runs.
    assert_eq!(
        lines[at + 2].trim(),
        r#"echo "build line: ${build[*]}""#,
        "the print of the array"
    );
    assert_eq!(
        lines[at + 3].trim(),
        r#""${build[@]}""#,
        "the run of the array"
    );
    assert_eq!(lines[at + 4].trim(), "done");
    let step = lines[..at]
        .iter()
        .rposition(|line| line.trim_start().starts_with("- name:"))
        .expect("the step that holds the line");
    assert_eq!(lines[step].trim(), "- name: Build the host executables");

    // Nothing else in the step builds or prints a build: one definition, one print, one run of the
    // array, and no second build line.
    let end = lines[at..]
        .iter()
        .position(|line| {
            let line = line.trim_start();
            line.starts_with('#') || line.starts_with("- name:")
        })
        .map_or(lines.len(), |after| at + after);
    let own = lines[step..end].join("\n");
    assert_eq!(own.matches("cargo build").count(), 1, "build lines");
    assert_eq!(
        own.matches("build=(").count(),
        1,
        "definitions of the array"
    );
    assert_eq!(own.matches("${build[*]}").count(), 1, "prints of the array");
    assert_eq!(
        own.matches(r#""${build[@]}""#).count(),
        1,
        "runs of the array"
    );
}

/// The release tool is built, and the kind of the cut settled, before the first program is built:
/// the build step reads the kind from the step that settles it.
#[test]
fn the_kind_of_the_cut_is_settled_before_any_program_is_built() {
    let text = workflow("release-tree.yml");
    let at = |name: &str| {
        text.find(&format!("- name: {name}\n"))
            .unwrap_or_else(|| panic!("no step {name}"))
    };
    let tool = at("Build the release tool");
    let settled = at("Settle the kind of this cut");
    let built = at("Build the host executables");
    assert!(tool < settled, "the tool is built first");
    assert!(settled < built, "the kind is settled before the programs");
    assert_eq!(text.matches("kr-release cut").count(), 1);
}

/// No release workflow types the lock of a bundled catalogue: each names the plugins commit through
/// the tool, which reads the lock of the cut's own bundle, and the host's workflow stops unless
/// the tool says the cut is a tester cut.
#[test]
fn no_release_workflow_names_a_bundled_lock() {
    for (name, asks) in [
        ("release-tree.yml", 2),
        ("release-host.yml", 1),
        ("release-windows.yml", 1),
    ] {
        let text = workflow(name);
        assert!(
            !text.contains("bundled-plugins"),
            "{name} names a bundled catalogue"
        );
        assert_eq!(
            text.matches("plugins-commit --checkout").count(),
            asks,
            "{name}"
        );
    }
    let host = workflow("release-host.yml");
    assert!(host.contains(r#"[ "$cut" = tester ] ||"#));
    let seal = host
        .find("- name: Seal each tree")
        .expect("the step that seals");
    let held = host
        .find("- name: Hold the cut to the tester's")
        .expect("the step that holds the cut");
    assert!(held < seal, "the cut is held before the trees are sealed");
}

/// Every `Cargo.toml` of the repository below `directory`, but those of build folders.
fn manifests(directory: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(directory).expect("a directory") {
        let entry = entry.expect("an entry");
        let name = entry.file_name();
        if entry.file_type().expect("a type").is_dir() {
            let hidden = name.to_string_lossy().starts_with('.');
            if !hidden && !matches!(name.to_str(), Some("target" | "node_modules")) {
                manifests(&entry.path(), found);
            }
        } else if name == "Cargo.toml" {
            found.push(entry.path());
        }
    }
}

/// No manifest but the catalogue's own names the feature: no program, test or workspace member sets
/// it, and the catalogue's manifest does define it, which is the control of the search.
#[test]
fn no_manifest_but_the_catalogues_own_names_the_tester_feature() {
    let mut found = Vec::new();
    manifests(&repository(), &mut found);
    assert!(
        found.len() > 10,
        "the search reads the repository's manifests"
    );
    let own = repository().join("crates/kr-plugin-catalogue/Cargo.toml");
    let mut naming = Vec::new();
    for path in &found {
        let text = std::fs::read_to_string(path).expect("a manifest");
        if text.contains("tester-trust") {
            naming.push(
                path.strip_prefix(repository())
                    .unwrap_or(path)
                    .display()
                    .to_string(),
            );
        }
    }
    let own_shown = own
        .strip_prefix(repository())
        .unwrap_or(&own)
        .display()
        .to_string();
    assert_eq!(naming, [own_shown], "the manifests that name the feature");

    // The catalogue's own manifest defines the feature and does not turn it on by default, directly
    // or through a feature that the default list names.
    let manifest: toml_edit::DocumentMut = std::fs::read_to_string(&own)
        .expect("the catalogue's manifest")
        .parse()
        .expect("TOML");
    let features = manifest["features"].as_table().expect("the features");
    assert!(
        features.contains_key("tester-trust"),
        "the control: the catalogue defines the feature"
    );
    let mut on_by_default = BTreeSet::new();
    let mut pending = features_listed(features, "default");
    while let Some(name) = pending.pop() {
        if on_by_default.insert(name.clone()) {
            pending.extend(features_listed(features, &name));
        }
    }
    assert!(
        !on_by_default.contains("tester-trust"),
        "the default features turn the tester feature on: {on_by_default:?}"
    );
}

/// What the feature `name` of a manifest lists, as text: nothing when it is not defined.
fn features_listed(features: &toml_edit::Table, name: &str) -> Vec<String> {
    features
        .get(name)
        .and_then(toml_edit::Item::as_array)
        .map(|listed| {
            listed
                .iter()
                .filter_map(toml_edit::Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// Every cargo configuration file of the repository below `directory`: a `config` or `config.toml`
/// in a `.cargo` folder. Build folders and the other hidden folders are left out.
fn cargo_configurations(directory: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(directory).expect("a directory") {
        let entry = entry.expect("an entry");
        let name = entry.file_name().to_string_lossy().into_owned();
        if entry.file_type().expect("a type").is_dir() {
            let hidden = name.starts_with('.') && name != ".cargo";
            if !hidden && !matches!(name.as_str(), "target" | "node_modules") {
                cargo_configurations(&entry.path(), found);
            }
        } else if matches!(name.as_str(), "config" | "config.toml")
            && directory
                .file_name()
                .is_some_and(|folder| folder == ".cargo")
        {
            found.push(entry.path());
        }
    }
}

/// The feature's name, read as text, stands in no cargo configuration file of the repository. It
/// stands in three workflow lines only: the release tree's one build line, which adds it to the
/// controller's build arguments, and the gate's two check lines, which lint and test the catalogue
/// crate with it. The check lines ship no program. Any other line that names it, in a flags
/// variable among them, fails the case, and the message shows the line. The case evaluates no
/// variable and reads none from outside: a value that a run is given by the forge's own settings is
/// not read here.
#[test]
fn the_tester_feature_is_named_in_no_cargo_configuration_and_in_one_build_line_and_the_gates_two_check_lines_only()
 {
    let mut configurations = Vec::new();
    cargo_configurations(&repository(), &mut configurations);
    assert!(
        configurations
            .iter()
            .any(|path| path.ends_with(".cargo/config.toml")),
        "the search reads the repository's own configuration: {configurations:?}"
    );
    for path in &configurations {
        let text = std::fs::read_to_string(path).expect("a configuration file");
        assert!(
            !text.contains("tester-trust"),
            "{} names the tester feature",
            path.display()
        );
    }

    let mut naming = Vec::new();
    for (name, text) in workflows() {
        for line in text.lines().filter(|line| line.contains("tester-trust")) {
            naming.push((name.clone(), line.trim().to_owned()));
        }
    }
    // The lines are compared in sorted order, as the directory's own order is not fixed. Each is
    // given word for word with its file: the gate's lint line and test line of the catalogue crate,
    // and the release tree's one build line.
    naming.sort();
    assert_eq!(
        naming,
        [
            (
                "core-ci.yml".to_owned(),
                "cargo clippy --locked -p kr-plugin-catalogue --all-targets --features tester-trust -- -D warnings".to_owned()
            ),
            (
                "core-ci.yml".to_owned(),
                "run: cargo test --locked -p kr-plugin-catalogue --features tester-trust".to_owned()
            ),
            (
                "release-tree.yml".to_owned(),
                "build+=(--features kr-plugin-catalogue/tester-trust)".to_owned()
            ),
        ],
        "the workflow lines that name the tester feature: the one build line and the gate's two check lines, and no other"
    );
}

/// Of the packages that the release programs are built from, the controller's and the command
/// line's link the catalogue the feature belongs to, and no other does: the command line links it
/// through the controller's library, without the feature, and the feature rides only the
/// controller's own build line, which the workflow's case above holds. The question is asked for
/// every target, of the workspace's default features and the normal and build edges of the graph
/// (not the development edges), and the packages that it is asked about are the programs that
/// `scripts/release-programs.json` lists. It reads one dependency graph and not what each program
/// holds after linking.
#[test]
fn only_the_controller_and_the_command_line_of_the_release_programs_link_the_catalogue() {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let root = tempfile::tempdir().expect("a directory");
    let mut tree = Command::new(cargo);
    tree.args([
        "tree",
        "--locked",
        "--offline",
        "--workspace",
        "--target",
        "all",
    ])
    .args(["--invert", "kr-plugin-catalogue", "--edges", "normal,build"])
    .args(["--prefix", "none", "--format", "{p}"]);
    StartedEnvironment::within(root.path()).apply_keeping(&mut tree, &CARGO_ENVIRONMENT);
    // On Unix the started environment gives the program a home folder of the case's own and clears
    // the rest, so where cargo and the toolchain keep what they need under the person's home is
    // named here, when no variable names it. On Windows the started environment leaves the test
    // program's own as it is, and this block names a place only where `HOME` is set.
    if let Some(home) = std::env::var_os("HOME") {
        for (name, folder) in [("CARGO_HOME", ".cargo"), ("RUSTUP_HOME", ".rustup")] {
            if std::env::var_os(name).is_none() {
                tree.env(name, Path::new(&home).join(folder));
            }
        }
    }
    tree.current_dir(repository());
    let output = bounded(&mut tree, TREE_BOUND, "cargo tree");
    assert!(
        output.status.success(),
        "cargo tree failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let dependents: BTreeSet<String> = String::from_utf8(output.stdout)
        .expect("the tree is text")
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .map(str::to_owned)
        .collect();
    assert!(
        dependents.contains("kr-plugin-catalogue"),
        "the tree starts at the catalogue"
    );

    let programs: serde_json::Value = serde_json::from_slice(
        &std::fs::read(repository().join("scripts/release-programs.json")).expect("the programs"),
    )
    .expect("JSON");
    let linking: BTreeSet<String> = programs["programs"]
        .as_array()
        .expect("programs")
        .iter()
        .filter_map(|program| program["package"].as_str())
        .filter(|package| dependents.contains(*package))
        .map(str::to_owned)
        .collect();
    assert_eq!(
        linking,
        BTreeSet::from(["kr-cli".to_owned(), "kr-controller".to_owned()])
    );
}
