//! What the source says about how the application's reconnect loops are built.

use std::path::{Path, PathBuf};

/// Every Rust file under `dir`.
fn files(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("a readable directory") {
        let path = entry.expect("an entry").path();
        if path.is_dir() {
            files(&path, found);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            found.push(path);
        }
    }
}

/// The code lines of every source file that build a reconnect loop with `constructor`, as the
/// file's path from the source folder, with `/` between its parts, and the line.
fn builders(constructor: &str) -> Vec<(String, String)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut found = Vec::new();
    files(&root, &mut found);
    let mut lines = Vec::new();
    for path in found {
        let name = path
            .strip_prefix(&root)
            .expect("a file under the source folder")
            .components()
            .map(|part| part.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        let text = std::fs::read_to_string(&path).expect("a readable file");
        for line in text.lines() {
            if line.contains(constructor) && !line.trim_start().starts_with("//") {
                lines.push((name.clone(), line.trim().to_owned()));
            }
        }
    }
    lines
}

/// The keeper of a host, the watch of an opened session and the retries of the decision that takes
/// a pairing up are the loops a fleet of devices runs at one moment after the same outage, and each
/// spreads its first retry. The decision builds its ladder once and starts it over by the loop's own
/// method. The one other loop reads only the ceiling of the ladder, which spreading leaves as it is.
#[test]
fn the_keeper_and_the_session_watch_spread_their_first_retry() {
    let spreading = builders("ReconnectLoop::spreading_first_wait(");
    let mut places: Vec<&str> = spreading.iter().map(|(name, _)| name.as_str()).collect();
    places.sort_unstable();
    assert_eq!(
        places,
        ["connection.rs", "standing.rs", "takeup.rs"],
        "each loop is built once, by the spreading constructor: {spreading:?}"
    );

    let plain = builders("ReconnectLoop::new(");
    assert_eq!(
        plain
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>(),
        ["standing.rs"],
        "a loop built plainly is the ladder's ceiling and nothing else: {plain:?}"
    );
    let standing =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/standing.rs"))
            .expect("a readable file");
    let pause = standing
        .split("fn pause(")
        .nth(1)
        .and_then(|rest| rest.split("\n}\n").next())
        .expect("the pause is there");
    assert!(
        pause.contains("ReconnectLoop::new(") && pause.contains(".ceiling()"),
        "the plain loop is the one that gives the pause its ceiling: {pause}"
    );

    assert!(
        builders("ReconnectLoop::default(").is_empty(),
        "no loop is built by the default constructor"
    );
}
