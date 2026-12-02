//! Writes the generated JSON Schema, the method table and the cross-language vectors.
//!
//! Three output roots, because the three are consumed differently: the schema and the method table
//! feed the TypeScript build, the vectors are conformance material both languages read, and the
//! method index is documentation. The check also fails when a method in the table is named in no
//! document, or when an index link no longer lands on its section.
//!
//! ```text
//! kr-protocol-gen                   write the files
//! kr-protocol-gen --check           fail when the committed files differ or a method is undocumented
//! kr-protocol-gen --out-dir P       write the schema to P instead of packages/protocol/schema
//! kr-protocol-gen --fixtures-dir P  write the vectors to P instead of fixtures
//! kr-protocol-gen --docs-dir P      write the index to, and read the documentation from, P
//! kr-protocol-gen --retain L --commit C           cut retained level L from the release at C
//! kr-protocol-gen --release-commit L C            move level L's record to release C, the release before this one, if its schema is the kept one
//! kr-protocol-gen --predecessor                   print the level, commit and tag of the release before this one, which has to be the newest retained level
//! kr-protocol-gen --in-level [--without-the-cut]  fail unless this commit has the surface and the public contract of every release at its level; a commit that moves the level runs the cut's check too, unless it is told it has been run, and any other runs the check that holds the narrower table's entries to those releases
//! kr-protocol-gen --level-releases                print `<tag> <commit>` for every release at this commit's level except this commit's own
//! kr-protocol-gen --public-contract               report what a client of an earlier release cannot read of this commit's schema, and fail on it once public 1.0 is frozen
//! kr-protocol-gen --census --base TAG --head COMMIT [--complete] [--content] [--strict-base] [--cli-base FILE --cli-head FILE]
//!                                                 print one keyed line for every difference between the release TAG and COMMIT, and fail when an input cannot be read or two lines share an identity; --complete also fails on an input the census does not read yet, --content prints the lines alone, --strict-base also fails when TAG is not the release the head's record names
//! kr-protocol-gen --guard --head COMMIT          compare COMMIT with every release of its level by ten classes of permitted change, and fail on every other line
//! kr-protocol-gen --lock-range BASE HEAD         print the lock's lines and one line for each store that differs between the two commits, which need be no release; fail when a commit or the lock cannot be read
//! ```

#[cfg(test)]
mod arrival_tests;
mod census;
#[cfg(test)]
mod census_tests;
mod command_line;
#[cfg(all(test, unix))]
mod command_line_tests;
mod guard;
#[cfg(test)]
mod guard_tests;
mod in_level;
#[cfg(test)]
mod level_tests;
mod limits;
#[cfg(test)]
mod limits_tests;
mod method_index;
mod predecessor;
mod public_contract;
mod public_majors;
mod releases;
mod retained;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use kr_protocol::schema::generated_files;
use kr_protocol::vectors::{PUSH_FILE_NAME, SERVICE_REQUESTS_FILE_NAME, SERVICES_FILE_NAME};

fn default_out_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/protocol/schema")
}

fn default_fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures")
}

fn default_docs_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs")
}

/// What a worker serves, as `kr_protocol::worker_surface` has it.
fn worker_surface_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../kr-protocol/worker-surface.json")
}

/// Every generated vector file, with the directory it belongs in under the fixtures root.
fn vector_files() -> Vec<(PathBuf, String)> {
    kr_protocol::vectors::generated_files()
        .into_iter()
        .map(|(name, contents)| {
            let area = if name == SERVICE_REQUESTS_FILE_NAME || name == SERVICES_FILE_NAME {
                "service"
            } else if name == PUSH_FILE_NAME {
                "push"
            } else if name == kr_protocol::metrics::VECTOR_FILE_NAME {
                "metrics"
            } else {
                unreachable!("every vector file names its area")
            };
            (PathBuf::from(area).join(name), contents)
        })
        .collect()
}

fn main() -> ExitCode {
    let mut check = false;
    let mut out_dir = default_out_dir();
    let mut fixtures_dir = default_fixtures_dir();
    let mut docs_dir = default_docs_dir();
    let mut retain: Option<String> = None;
    let mut commit: Option<String> = None;
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    match invocation(&arguments) {
        Invocation::Census(options) => return run_census(&options),
        Invocation::LockRange { base, head } => return run_lock_range(&base, &head),
        Invocation::Guard { head } => return run_guard(&head),
        Invocation::Refused(reason) => {
            eprintln!("{reason}");
            return ExitCode::from(2);
        }
        Invocation::Other => {}
    }
    let mut arguments = arguments.into_iter();
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--check" => check = true,
            "--out-dir" => match arguments.next() {
                Some(value) => out_dir = PathBuf::from(value),
                None => {
                    eprintln!("--out-dir needs a path");
                    return ExitCode::FAILURE;
                }
            },
            "--fixtures-dir" => match arguments.next() {
                Some(value) => fixtures_dir = PathBuf::from(value),
                None => {
                    eprintln!("--fixtures-dir needs a path");
                    return ExitCode::FAILURE;
                }
            },
            "--docs-dir" => match arguments.next() {
                Some(value) => docs_dir = PathBuf::from(value),
                None => {
                    eprintln!("--docs-dir needs a path");
                    return ExitCode::FAILURE;
                }
            },
            "--retain" => match arguments.next() {
                Some(value) => retain = Some(value),
                None => {
                    eprintln!("--retain needs a level");
                    return ExitCode::FAILURE;
                }
            },
            "--commit" => match arguments.next() {
                Some(value) => commit = Some(value),
                None => {
                    eprintln!("--commit needs a full commit");
                    return ExitCode::FAILURE;
                }
            },
            "--release-commit" => {
                let (Some(level), Some(commit)) = (arguments.next(), arguments.next()) else {
                    eprintln!("--release-commit needs a level and a full commit");
                    return ExitCode::FAILURE;
                };
                return match retained::release_commit(&level, &commit) {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(error) => {
                        eprintln!("{error}");
                        ExitCode::FAILURE
                    }
                };
            }
            "--in-level" => {
                // A commit that moves the level has its cut checked in the same run, unless the
                // caller has made that check already and asks for the comparison alone.
                let cut = !std::env::args().any(|argument| argument == "--without-the-cut");
                return match in_level::run(&retained::repository(), cut) {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(error) => {
                        eprintln!("{error}");
                        ExitCode::FAILURE
                    }
                };
            }
            "--level-releases" => {
                return match in_level::print_level_releases(&retained::repository()) {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(error) => {
                        eprintln!("{error}");
                        ExitCode::FAILURE
                    }
                };
            }
            "--public-contract" => {
                return match public_contract::run(&retained::repository()) {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(error) => {
                        eprintln!("{error}");
                        ExitCode::FAILURE
                    }
                };
            }
            "--without-the-cut" => {
                if !std::env::args().any(|argument| argument == "--in-level") {
                    eprintln!("--without-the-cut goes with --in-level");
                    return ExitCode::FAILURE;
                }
            }
            "--predecessor" => {
                return match retained::release_before() {
                    Ok(line) => {
                        println!("{line}");
                        ExitCode::SUCCESS
                    }
                    Err(error) => {
                        eprintln!("{error}");
                        ExitCode::FAILURE
                    }
                };
            }
            "--help" | "-h" => {
                println!(
                    "kr-protocol-gen [--check] [--out-dir <path>] [--fixtures-dir <path>] \
                     [--docs-dir <path>] | --retain <level> --commit <commit> | \
                     --release-commit <level> <commit> | --predecessor | --in-level [--without-the-cut] | \
                     --level-releases | --public-contract | --census --base <tag> --head <commit> \
                     [--complete] [--content] [--strict-base] [--cli-base <file> --cli-head <file>] | \
                     --lock-range <base> <head>"
                );
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("unknown argument: {other}");
                return ExitCode::FAILURE;
            }
        }
    }

    if let Some(level) = retain {
        let Some(commit) = commit else {
            eprintln!("--retain needs --commit");
            return ExitCode::FAILURE;
        };
        return match retained::retain(&level, &commit) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("{error}");
                ExitCode::FAILURE
            }
        };
    }

    let files: Vec<(PathBuf, String)> = generated_files()
        .into_iter()
        .map(|(name, contents)| (out_dir.join(name), contents))
        .chain(
            vector_files()
                .into_iter()
                .map(|(relative, contents)| (fixtures_dir.join(relative), contents)),
        )
        .chain(std::iter::once((
            docs_dir.join(method_index::INDEX_PATH),
            method_index::render(),
        )))
        .chain(std::iter::once((
            worker_surface_path(),
            kr_protocol::worker_surface::document(),
        )))
        .collect();

    if check {
        run_check(&files, &docs_dir)
    } else {
        run_write(&files)
    }
}

/// What the arguments ask for, decided before any mode runs.
enum Invocation {
    /// A census, with the options its flags give.
    Census(census::CensusOptions),
    /// The lock alone over two commits.
    LockRange { base: String, head: String },
    /// The guard for a commit.
    Guard { head: String },
    /// No census: the other modes read the arguments themselves.
    Other,
    /// Arguments that cannot be a census, and why.
    Refused(String),
}

/// The flags that only a census takes.
const CENSUS_FLAGS: [&str; 7] = [
    "--base",
    "--head",
    "--cli-base",
    "--cli-head",
    "--complete",
    "--content",
    "--strict-base",
];

/// Reads `arguments` as a census, refuses a census flag where there is no `--census` and any other
/// argument beside one, and leaves every other invocation to the modes that read it.
fn invocation(arguments: &[String]) -> Invocation {
    if arguments.iter().any(|argument| argument == "--lock-range") {
        // A mode of its own: the flag, a base commit and a head commit, and nothing else. A value
        // never starts with `-`, so a flag after the flag is no commit.
        return match arguments {
            [flag, base, head]
                if flag == "--lock-range" && !base.starts_with('-') && !head.starts_with('-') =>
            {
                Invocation::LockRange {
                    base: base.clone(),
                    head: head.clone(),
                }
            }
            _ => Invocation::Refused(
                "--lock-range takes a base commit and a head commit and no other argument"
                    .to_owned(),
            ),
        };
    }
    if arguments.iter().any(|argument| argument == "--guard") {
        // A mode of its own: the flag, `--head` and a commit, and nothing else.
        return match arguments {
            [flag, head_flag, head]
                if flag == "--guard" && head_flag == "--head" && !head.starts_with('-') =>
            {
                Invocation::Guard { head: head.clone() }
            }
            _ => Invocation::Refused(
                "--guard takes --head and a commit and no other argument".to_owned(),
            ),
        };
    }
    if !arguments.iter().any(|argument| argument == "--census") {
        return match arguments
            .iter()
            .find(|argument| CENSUS_FLAGS.contains(&argument.as_str()))
        {
            Some(flag) => Invocation::Refused(format!("{flag} goes with --census")),
            None => Invocation::Other,
        };
    }
    let mut options = census::CensusOptions {
        base: String::new(),
        head: String::new(),
        complete: false,
        content: false,
        strict_base: false,
        command_line: None,
    };
    let (mut cli_base, mut cli_head): (Option<PathBuf>, Option<PathBuf>) = (None, None);
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    let mut walk = arguments.iter();
    while let Some(argument) = walk.next() {
        let is_census_flag = argument == "--census" || CENSUS_FLAGS.contains(&argument.as_str());
        if is_census_flag && !seen.insert(argument.as_str()) {
            return Invocation::Refused(format!("{argument} is given twice"));
        }
        match argument.as_str() {
            "--census" => {}
            "--complete" => options.complete = true,
            "--content" => options.content = true,
            "--strict-base" => options.strict_base = true,
            "--base" | "--head" | "--cli-base" | "--cli-head" => {
                // A value never starts with `-`: a flag after a flag that takes a value is no value.
                let Some(value) = walk.next().filter(|value| !value.starts_with('-')) else {
                    return Invocation::Refused(format!("{argument} needs a value"));
                };
                match argument.as_str() {
                    "--base" => options.base.clone_from(value),
                    "--head" => options.head.clone_from(value),
                    "--cli-base" => cli_base = Some(PathBuf::from(value)),
                    _ => cli_head = Some(PathBuf::from(value)),
                }
            }
            // Another mode, or an argument no mode knows, never runs beside a census.
            other => return Invocation::Refused(format!("{other} cannot go with --census")),
        }
    }
    if options.base.is_empty() || options.head.is_empty() {
        return Invocation::Refused("--census needs --base and --head".to_owned());
    }
    match (cli_base, cli_head) {
        (Some(base), Some(head)) => {
            options.command_line = Some(command_line::Crawls { base, head })
        }
        (None, None) => {}
        _ => return Invocation::Refused("--cli-base and --cli-head go together".to_owned()),
    }
    Invocation::Census(options)
}

/// Prints the census of `options` and exits 0 or 2: a census that cannot be read in full is never
/// a partial one.
fn run_census(options: &census::CensusOptions) -> ExitCode {
    print_report(&census::census(&retained::repository(), options))
}

fn print_report(report: &census::CensusReport) -> ExitCode {
    print!("{}", report.text);
    for error in &report.errors {
        eprintln!("{error}");
    }
    ExitCode::from(report.exit)
}

/// Prints the guard's report for `head` and exits 0, 1 or 2.
fn run_guard(head: &str) -> ExitCode {
    let report = guard::at_commit(&retained::repository(), head);
    print!("{}", report.text);
    for error in &report.errors {
        eprintln!("{error}");
    }
    ExitCode::from(report.exit)
}

/// Prints the lock over the range of two commits and exits 0 or 2.
fn run_lock_range(base: &str, head: &str) -> ExitCode {
    print_report(&census::lock_range(&retained::repository(), base, head))
}

fn run_check(files: &[(PathBuf, String)], docs_dir: &Path) -> ExitCode {
    let mut differences = 0usize;
    for (path, expected) in files {
        let expected = expected.as_str();
        match std::fs::read_to_string(path) {
            Ok(actual) if actual == expected => {}
            Ok(actual) => {
                differences += 1;
                eprintln!(
                    "{}: out of date ({} bytes on disk, {} bytes generated)",
                    path.display(),
                    actual.len(),
                    expected.len()
                );
                report_first_difference(&actual, expected);
            }
            Err(error) => {
                differences += 1;
                eprintln!("{}: {error}", path.display());
            }
        }
    }
    if differences > 0 {
        eprintln!("run `cargo run -p kr-protocol-gen` and commit the result");
    }
    let undocumented = match method_index::unnamed_methods(docs_dir) {
        Ok(undocumented) => undocumented,
        Err(error) => {
            eprintln!("{}: {error}", docs_dir.display());
            return ExitCode::FAILURE;
        }
    };
    if !undocumented.is_empty() {
        eprintln!(
            "{} registry methods are named in no document under {}:",
            undocumented.len(),
            docs_dir.display()
        );
        for name in &undocumented {
            eprintln!("  {name}");
        }
    }
    let broken = method_index::broken_links(docs_dir);
    if !broken.is_empty() {
        eprintln!(
            "{} method index links do not land on a section that names their method:",
            broken.len()
        );
        for description in &broken {
            eprintln!("  {description}");
        }
    }
    let mut retained_problems = retained::problems(&retained::retained_dir());
    if let Err(found) = kr_protocol::retained::check() {
        retained_problems.extend(found);
    }
    if !retained_problems.is_empty() {
        eprintln!(
            "{} problems with the retained levels (crates/kr-protocol/retained):",
            retained_problems.len()
        );
        for problem in &retained_problems {
            eprintln!("  {problem}");
        }
    }
    if differences > 0
        || !undocumented.is_empty()
        || !broken.is_empty()
        || !retained_problems.is_empty()
    {
        return ExitCode::FAILURE;
    }
    println!(
        "generated files are up to date, every method is documented and the retained levels hold"
    );
    ExitCode::SUCCESS
}

fn report_first_difference(actual: &str, expected: &str) {
    for (number, (left, right)) in actual.lines().zip(expected.lines()).enumerate() {
        if left != right {
            eprintln!("  first difference at line {}", number + 1);
            eprintln!("    on disk:   {left}");
            eprintln!("    generated: {right}");
            return;
        }
    }
    eprintln!(
        "  the files share a prefix; on disk has {} lines and generated has {}",
        actual.lines().count(),
        expected.lines().count()
    );
}

fn run_write(files: &[(PathBuf, String)]) -> ExitCode {
    for (path, contents) in files {
        if let Some(parent) = path.parent()
            && let Err(error) = std::fs::create_dir_all(parent)
        {
            eprintln!("{}: {error}", parent.display());
            return ExitCode::FAILURE;
        }
        if let Err(error) = std::fs::write(path, contents) {
            eprintln!("{}: {error}", path.display());
            return ExitCode::FAILURE;
        }
        println!("wrote {}", path.display());
    }
    ExitCode::SUCCESS
}
