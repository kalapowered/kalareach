//! The run's identities: what was tested, with what, where.
//!
//! Section 29 asks for results "with exact version/profile identities". Each identity is read from
//! the thing itself at run time, and one that cannot be read is recorded as unknown rather than
//! guessed.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Component, Path};
use std::process::Command;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::id::{ACCEPTANCE_ROWS, PERFORMANCE_ROWS, SECTIONS};
use crate::plan_file::PLAN_PATH;

/// The commit the run tested.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Commit {
    /// Its full identifier, or `unknown`.
    pub id: String,
    /// Whether tracked files differed from it.
    pub modified: bool,
}

/// The name this program gives itself in a result.
pub const TOOL_NAME: &str = "kr-conformance";

/// The bounds of the identifier grammar this program reads: the specification's last section and
/// the last row of each of its two tables of rows. They are the program's own limits, not a
/// digest of the tables: a tool release does not prove which revision of the specification a
/// repository cites.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bounds {
    /// The last section.
    pub sections: u8,
    /// The last row of section 21's acceptance table.
    pub acceptance_rows: u16,
    /// The last row of section 27's performance table.
    pub performance_rows: u16,
}

/// Where the program came from, when the caller says it is the tested tree's own build.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolSource {
    /// The program was built from the tree it tested.
    Tree,
}

/// The program that wrote the result. `release` and `source` are a caller's declaration: the
/// program cannot check either.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tool {
    /// `kr-conformance`.
    pub name: String,
    /// The crate's version.
    pub version: String,
    /// The release the caller said this program is, as given.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release: Option<String>,
    /// Where the caller said this program was built.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<ToolSource>,
    /// The identifier grammar's bounds.
    pub bounds: Bounds,
}

/// The plan file a run read.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PlanRecord {
    /// Its path relative to the repository, with forward slashes; the file's name alone for a plan
    /// that does not lie under the repository.
    pub path: String,
    /// The SHA-256 of the bytes that were read, in lowercase hexadecimal.
    pub sha256: String,
}

/// What the caller declared about where the program came from, once checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Origin {
    /// `--tool-release`, as given.
    pub release: Option<String>,
    /// `--tool-source`.
    pub source: Option<ToolSource>,
}

/// The toolchain.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Toolchain {
    /// `rustc --version`, where the plan has Rust.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rustc: Option<String>,
    /// `cargo --version`, where the plan has Rust.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cargo: Option<String>,
    /// `node --version`, where a selected step runs `node` or `pnpm`.
    pub node: Option<String>,
    /// `pnpm --version`, where a selected step runs `node` or `pnpm`.
    pub pnpm: Option<String>,
    /// The version of the TypeScript compiler that read the map, where the map read TypeScript.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub typescript: Option<String>,
    /// What the phone applications' unit tests ran with, as their scripts report it: the JDK and
    /// Gradle, or Xcode and the simulator. Empty where that group did not run.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub phones: BTreeMap<String, String>,
}

/// The machine.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct System {
    /// `linux`, `macos` or `windows`.
    pub os: String,
    /// The release the system reports.
    pub release: String,
    /// The processor architecture.
    pub arch: String,
    /// The target triple the toolchain builds for here.
    pub target: String,
}

/// A package and its version.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct PackageVersion {
    /// Its name.
    pub name: String,
    /// Its version.
    pub version: String,
}

/// The terminal profile the host presents, as the file the plan names states it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TerminalProfile {
    /// The profile's name and revision.
    pub profile: String,
    /// The `TERM` a session is given.
    pub term: String,
}

fn output(program: &str, arguments: &[&str], directory: &Path) -> Option<String> {
    let output = Command::new(program)
        .args(arguments)
        .current_dir(directory)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .filter(|text| !text.is_empty())
}

/// The commit at `root`.
#[must_use]
pub fn commit(root: &Path) -> Commit {
    Commit {
        id: output("git", &["rev-parse", "HEAD"], root).unwrap_or_else(|| "unknown".to_owned()),
        modified: output(
            "git",
            &["status", "--porcelain", "--untracked-files=no"],
            root,
        )
        .is_some(),
    }
}

/// The program that writes a result, with what the caller declared about where it came from.
#[must_use]
pub fn tool(release: Option<&str>, source: Option<ToolSource>) -> Tool {
    Tool {
        name: TOOL_NAME.to_owned(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        release: release.map(str::to_owned),
        source,
        bounds: Bounds {
            sections: SECTIONS,
            acceptance_rows: ACCEPTANCE_ROWS,
            performance_rows: PERFORMANCE_ROWS,
        },
    }
}

/// What `--tool-release` and `--tool-source` declare, as the text after each option, or the reason
/// they are refused.
///
/// # Errors
///
/// Returns the reason when both are given, when the source is not `tree`, or when the release is
/// empty.
pub fn declared_origin(release: Option<&str>, source: Option<&str>) -> Result<Origin, String> {
    if release.is_some() && source.is_some() {
        return Err(
            "--tool-release and --tool-source are two answers to where the program came from: \
             give one of them"
                .to_owned(),
        );
    }
    let source = match source {
        None => None,
        Some("tree") => Some(ToolSource::Tree),
        Some(other) => {
            return Err(format!(
                "--tool-source takes the word tree, which says the program was built from the \
                 tree it tests, and not {other:?}"
            ));
        }
    };
    if release == Some("") {
        return Err("--tool-release is empty: it takes the text of the release".to_owned());
    }
    Ok(Origin {
        release: release.map(str::to_owned),
        source,
    })
}

/// The path the result records for the plan file: relative to `root` with forward slashes when the
/// plan lies under it, decided on the paths as given with no file read and no link resolved, and
/// the file's name alone otherwise. `None` is the repository's own plan.
#[must_use]
pub fn plan_path(root: &Path, plan: Option<&Path>) -> String {
    let Some(plan) = plan else {
        return PLAN_PATH.to_owned();
    };
    let absolute = |path: &Path| std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let (root, plan) = (absolute(root), absolute(plan));
    if let Ok(inside) = plan.strip_prefix(&root) {
        // A part that goes up or stays in place leaves the root, whatever it starts with.
        let parts: Vec<_> = inside.components().collect();
        if !parts.is_empty()
            && parts
                .iter()
                .all(|part| matches!(part, Component::Normal(_)))
        {
            return parts
                .iter()
                .map(|part| part.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
        }
    }
    plan.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The SHA-256 of `bytes`, in lowercase hexadecimal.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .fold(String::with_capacity(64), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

/// The toolchain: Rust's compiler and Cargo when the plan has Rust, Node and pnpm when a selected
/// step runs them.
#[must_use]
pub fn toolchain(root: &Path, rust: bool, javascript: bool) -> Toolchain {
    let unknown = || "unknown".to_owned();
    Toolchain {
        rustc: rust.then(|| output("rustc", &["--version"], root).unwrap_or_else(unknown)),
        cargo: rust.then(|| output("cargo", &["--version"], root).unwrap_or_else(unknown)),
        node: javascript
            .then(|| output("node", &["--version"], root))
            .flatten(),
        pnpm: javascript
            .then(|| output("pnpm", &["--version"], root))
            .flatten(),
        typescript: None,
        phones: BTreeMap::new(),
    }
}

/// The machine.
#[must_use]
pub fn system(root: &Path) -> System {
    let release = if cfg!(target_os = "macos") {
        output("sw_vers", &["-productVersion"], root).map(|version| format!("macOS {version}"))
    } else if cfg!(target_os = "linux") {
        std::fs::read_to_string("/etc/os-release")
            .ok()
            .and_then(|text| {
                text.lines()
                    .find_map(|line| line.strip_prefix("PRETTY_NAME="))
                    .map(|name| name.trim_matches('"').to_owned())
            })
    } else {
        output("cmd", &["/C", "ver"], root)
    };
    let kernel = if cfg!(unix) {
        output("uname", &["-sr"], root)
    } else {
        None
    };
    let release = match (release, kernel) {
        (Some(release), Some(kernel)) => format!("{release}, {kernel}"),
        (Some(release), None) => release,
        (None, Some(kernel)) => kernel,
        (None, None) => "unknown".to_owned(),
    };
    let target = output("rustc", &["-vV"], root)
        .and_then(|text| {
            text.lines()
                .find_map(|line| line.strip_prefix("host: "))
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "unknown".to_owned());
    System {
        os: std::env::consts::OS.to_owned(),
        release,
        arch: std::env::consts::ARCH.to_owned(),
        target,
    }
}

/// The terminal profile, from the file the plan names, relative to `root`.
#[must_use]
pub fn terminal_profile(root: &Path, path: &str) -> TerminalProfile {
    let value: Value = std::fs::read_to_string(root.join(path))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or(Value::Null);
    let read = |field: &str| value[field].as_str().unwrap_or("unknown").to_owned();
    TerminalProfile {
        profile: read("profile"),
        term: read("term"),
    }
}

/// The versions of the TypeScript packages in `directories`.
#[must_use]
pub fn typescript_packages(root: &Path, directories: &[String]) -> Vec<PackageVersion> {
    directories
        .iter()
        .filter_map(|directory| {
            let text = std::fs::read_to_string(root.join(directory).join("package.json")).ok()?;
            let value: Value = serde_json::from_str(&text).ok()?;
            Some(PackageVersion {
                name: value["name"].as_str()?.to_owned(),
                version: value["version"].as_str()?.to_owned(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_machine_is_named_by_what_it_reports() {
        let system = system(Path::new("."));
        assert_eq!(system.os, std::env::consts::OS);
        assert!(!system.target.is_empty());
    }
}
