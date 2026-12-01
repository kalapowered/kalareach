//! `kr-conformance`: builds the identifier map, runs the suites that hold keyed tests and writes
//! the result keyed by identifier.
//!
//! ```text
//! kr-conformance run --root <repository> --evidence <directory> [--group <name>]...
//!                    [--applications <cache>] [--all-terminals] [--plan <file>]
//!                    [--typescript-compiler <directory>]
//!                    [--tool-release <text> | --tool-source tree]
//! kr-conformance map --root <repository> [--typescript] [--plan <file>]
//!                    [--typescript-compiler <directory>]
//! kr-conformance summarize --result <result.json> --out <summary.json>
//! ```
//!
//! `scripts/run-conformance.sh` is the way in: it fetches the applications, builds this binary and
//! runs it. The exit status is 0 when the run passed, 1 when it ran and did not, and 2 when it was
//! refused before running anything: a plan file that is missing or refused, a malformed identifier,
//! a row outside section 21's or section 27's table, an evidence directory outside the platform's
//! temporary directory, a map that cannot be trusted, or a usage error such as an option with no
//! value or a group the plan does not have.
//!
//! `--tool-release` and `--tool-source tree` are a caller's declaration of where this program came
//! from: the release it is, or that it was built from the tree it tests. The program cannot check
//! either, records each as given, and refuses the two together, a source other than `tree` and an
//! empty release. `map` reads them as it reads `--part`, and does nothing with them.
//!
//! `summarize` writes the public summary of a result and exits 0 whatever that summary says about
//! the run; it exits 2, with its reason and no file written, when the result cannot be read as a
//! result of this schema or when `--out` exists.

use std::path::PathBuf;
use std::process::ExitCode;

use kr_conformance::evidence;
use kr_conformance::identity::{self, ToolSource};
use kr_conformance::plan::Platform;
use kr_conformance::plan_file::Plan;
use kr_conformance::public_summary;
use kr_conformance::report::{self, Options, Stopped};

/// Ends the run by the signal it was sent. `emulate_default_handler` of signal-hook sets the
/// signal's default action and raises the signal on this process, so the run ends by that signal
/// and the call does not return; it aborts the process when the signal cannot be raised. The exit
/// status of 128 plus the number is only for a number the library has no default action for, which
/// INT and TERM, the signals the report records, are not.
fn ended_by(signal: i32) -> ExitCode {
    #[cfg(unix)]
    let _ = signal_hook::low_level::emulate_default_handler(signal);
    ExitCode::from(u8::try_from(128 + signal).unwrap_or(1))
}

fn usage(problem: &str) -> ExitCode {
    eprintln!("kr-conformance: {problem}");
    eprintln!(
        "usage: kr-conformance run --root <repository> --evidence <directory> [--group <name>]... \
         [--applications <cache>] [--all-terminals] [--part <number>/<parts>] [--plan <file>] \
         [--typescript-compiler <directory>] [--tool-release <text> | --tool-source tree]\n       \
         kr-conformance map --root <repository> [--typescript] [--plan <file>] \
         [--typescript-compiler <directory>]\n       kr-conformance summarize --result <file> \
         --out <file>"
    );
    ExitCode::from(2)
}

/// The command that writes the public summary of a result. It takes no repository and starts no
/// program.
fn summarize(arguments: &[String]) -> ExitCode {
    let mut result = None;
    let mut out = None;
    let mut rest = arguments.iter();
    while let Some(argument) = rest.next() {
        match argument.as_str() {
            "--result" => match value(&mut rest) {
                Some(path) => result = Some(PathBuf::from(path)),
                None => return usage("--result takes the path of the result file"),
            },
            "--out" => match value(&mut rest) {
                Some(path) => out = Some(PathBuf::from(path)),
                None => return usage("--out takes the path of the summary file to write"),
            },
            other => return usage(&format!("{other} is not an option of summarize")),
        }
    }
    let (Some(result), Some(out)) = (result, out) else {
        return usage("summarize needs --result and --out");
    };
    match public_summary::summarize(&result, &out) {
        Ok(()) => {
            println!("summary: {}", out.display());
            ExitCode::SUCCESS
        }
        Err(refusal) => {
            eprintln!("kr-conformance: refused: {refusal}");
            ExitCode::from(2)
        }
    }
}

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let Some(command) = arguments.first() else {
        return usage("no command");
    };
    // Cargo's runner for one test binary while a step's tests are listed, and while they are run.
    if command == "list-one" {
        return ExitCode::from(kr_conformance::run::list_one(&arguments[1..]));
    }
    if command == "run-one" {
        return ExitCode::from(kr_conformance::run::run_one(&arguments[1..]));
    }
    if command == "summarize" {
        return summarize(&arguments[1..]);
    }
    let mut root = None;
    let mut evidence_directory = None;
    let mut groups = Vec::new();
    let mut applications = None;
    let mut all_terminals = false;
    let mut typescript = false;
    let mut part = None;
    let mut plan_path = None;
    let mut typescript_compiler = None;
    let mut tool_release = None;
    let mut tool_source = None;
    let mut rest = arguments[1..].iter();
    while let Some(argument) = rest.next() {
        match argument.as_str() {
            "--root" => match value(&mut rest) {
                Some(path) => root = Some(PathBuf::from(path)),
                None => return usage("--root takes the path of the repository"),
            },
            "--evidence" => match value(&mut rest) {
                Some(path) => evidence_directory = Some(PathBuf::from(path)),
                None => return usage("--evidence takes the path of the evidence directory"),
            },
            "--applications" => match value(&mut rest) {
                Some(path) => applications = Some(PathBuf::from(path)),
                None => return usage("--applications takes the path of the applications cache"),
            },
            "--plan" => match value(&mut rest) {
                Some(path) => plan_path = Some(PathBuf::from(path)),
                None => return usage("--plan takes the path of a plan file"),
            },
            "--group" => match value(&mut rest) {
                Some(group) => groups.push(group.to_owned()),
                None => return usage("--group takes the name of a group of the plan"),
            },
            "--all-terminals" => all_terminals = true,
            "--part" => match rest.next().and_then(|text| parse_part(text)) {
                Some(chosen) => part = Some(chosen),
                None => {
                    return usage(
                        "--part takes <number>/<parts>, with 1 <= number <= parts <= 4294967295",
                    );
                }
            },
            "--typescript" => typescript = true,
            "--tool-release" => match value(&mut rest) {
                Some(text) => tool_release = Some(text),
                None => return usage("--tool-release takes the text of the release"),
            },
            "--tool-source" => match value(&mut rest) {
                Some(text) => tool_source = Some(text),
                None => return usage("--tool-source takes the word tree"),
            },
            "--typescript-compiler" => match value(&mut rest) {
                Some(path) => typescript_compiler = Some(PathBuf::from(path)),
                None => {
                    return usage(
                        "--typescript-compiler takes the path of a directory with the compiler installed",
                    );
                }
            },
            other => return usage(&format!("{other} is not an option")),
        }
    }
    let Some(root) = root else {
        return usage("--root is required");
    };
    let origin = match identity::declared_origin(tool_release, tool_source) {
        Ok(origin) => origin,
        Err(reason) => return usage(&reason),
    };
    // The plan is read before anything runs, and the groups are checked against it.
    let plan = match Plan::load(&root, plan_path.as_deref()) {
        Ok(plan) => plan,
        Err(refusal) => {
            eprintln!("kr-conformance: refused: {refusal}");
            return ExitCode::from(2);
        }
    };
    if let Some(unknown) = groups.iter().find(|group| !plan.groups.contains(group)) {
        return usage(&format!(
            "--group {unknown} is not a group of the plan; it has {}",
            plan.groups.join(", ")
        ));
    }
    match command.as_str() {
        "map" => map(root, plan, typescript, typescript_compiler),
        "run" => {
            let Some(evidence_directory) = evidence_directory else {
                return usage("--evidence is required");
            };
            run(
                root,
                plan,
                &evidence_directory,
                Asked {
                    groups,
                    applications,
                    all_terminals,
                    part,
                    typescript_compiler,
                    tool_release: origin.release,
                    tool_source: origin.source,
                },
            )
        }
        other => usage(&format!("{other} is not a command")),
    }
}

/// The value of an option: the next word, unless there is none or it is an option itself.
fn value<'a>(rest: &mut std::slice::Iter<'a, String>) -> Option<&'a str> {
    rest.next()
        .map(String::as_str)
        .filter(|word| !word.starts_with("--"))
}

/// A part of a plan as `<number>/<parts>`: the number of the part from 1, and the number of parts,
/// which is no more than `u32::MAX`: a plan has far fewer steps, and the products that place them in
/// parts stay far from the limits of a `usize`.
fn parse_part(text: &str) -> Option<(usize, usize)> {
    let (number, parts) = text.split_once('/')?;
    let (number, parts): (usize, usize) = (number.parse().ok()?, parts.parse().ok()?);
    (1..=parts)
        .contains(&number)
        .then_some((number, parts))
        .filter(|_| u32::try_from(parts).is_ok())
}

fn map(
    root: PathBuf,
    plan: Plan,
    typescript: bool,
    typescript_compiler: Option<PathBuf>,
) -> ExitCode {
    let options = Options {
        root,
        evidence: PathBuf::new(),
        selection: Some(Vec::new()),
        all_terminals: false,
        platform: Platform::current(),
        plan,
        typescript_compiler,
        applications: None,
        environment: Vec::new(),
        lister: PathBuf::new(),
        part: None,
        tool_release: None,
        tool_source: None,
        runner_base: PathBuf::new(),
    };
    let map = report::map_declared(&options, typescript);
    let tests: usize = map.keys.values().map(std::collections::BTreeMap::len).sum();
    println!(
        "{} identifiers keyed to {tests} tests; {} named only outside tests; {} refused; {} problems",
        map.keys.len(),
        map.references
            .keys()
            .filter(|identifier| !map.keys.contains_key(identifier))
            .count(),
        map.refused.len(),
        map.problems.len()
    );
    for refused in &map.refused {
        println!("refused {}: {}", refused.source, refused.refusal);
    }
    for problem in &map.problems {
        println!("problem: {problem}");
    }
    for warning in &map.warnings {
        println!("warning: {warning}");
    }
    if map.refused.is_empty() && map.problems.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(2)
    }
}

/// What a run is asked for besides the repository, its plan and the evidence directory.
struct Asked {
    groups: Vec<String>,
    applications: Option<PathBuf>,
    all_terminals: bool,
    part: Option<(usize, usize)>,
    typescript_compiler: Option<PathBuf>,
    tool_release: Option<String>,
    tool_source: Option<ToolSource>,
}

fn run(root: PathBuf, plan: Plan, evidence_directory: &std::path::Path, asked: Asked) -> ExitCode {
    let Asked {
        groups,
        applications,
        all_terminals,
        part,
        typescript_compiler,
        tool_release,
        tool_source,
    } = asked;
    let evidence = match evidence::check_directory(evidence_directory) {
        Ok(evidence) => evidence,
        Err(refused) => {
            eprintln!("kr-conformance: refused: {}", refused.0);
            return ExitCode::from(2);
        }
    };
    let selection = (!groups.is_empty()).then_some(groups);
    let selected = selection.clone().unwrap_or_else(|| plan.all_groups());
    let platform = Platform::current();
    let applications = match (plan.selects_applications(&selected), applications) {
        (true, Some(cache)) => match report::read_applications(&cache) {
            Ok(records) => Some(records),
            Err(problem) => {
                eprintln!("kr-conformance: {problem}");
                return ExitCode::from(2);
            }
        },
        (true, None) if plan.runs_applications(platform, &selected) => {
            return usage(
                "the applications group needs --applications <cache>, which the fetch step wrote",
            );
        }
        // Nothing is fetched here: each program is recorded with the reason the lock gives.
        (true, None) => match plan.applications.as_ref().map_or_else(
            || Err("the plan names no application lock".to_owned()),
            |lock| report::lock_applications(&root, &lock.lock, platform.name()),
        ) {
            Ok(records) => Some(records),
            Err(problem) => {
                eprintln!("kr-conformance: {problem}");
                return ExitCode::from(2);
            }
        },
        _ => None,
    };
    let lister = match std::env::current_exe() {
        Ok(lister) => lister,
        Err(error) => {
            eprintln!("kr-conformance: this program's own path could not be read: {error}");
            return ExitCode::from(2);
        }
    };
    let options = Options {
        root,
        evidence: evidence.clone(),
        selection,
        all_terminals,
        platform: Platform::current(),
        plan,
        typescript_compiler,
        applications,
        environment: Vec::new(),
        lister,
        part,
        tool_release,
        tool_source,
        runner_base: std::env::temp_dir(),
    };
    let document = match report::run(&options, &mut |line| eprintln!("{line}")) {
        Ok(document) => document,
        Err(Stopped::Refused(refused)) => {
            eprintln!(
                "kr-conformance: refused: {} mentions are not identifiers the report accepts",
                refused.len()
            );
            for refused in refused {
                eprintln!("  {}: {}", refused.source, refused.refusal);
            }
            return ExitCode::from(2);
        }
        Err(Stopped::Problems(problems)) => {
            eprintln!("kr-conformance: the map cannot be trusted:");
            for problem in problems {
                eprintln!("  {problem}");
            }
            return ExitCode::from(2);
        }
        Err(Stopped::Evidence(problem) | Stopped::Plan(problem)) => {
            eprintln!("kr-conformance: refused: {problem}");
            return ExitCode::from(2);
        }
        Err(Stopped::PrivateCopy(problem) | Stopped::Scratch(problem) | Stopped::Host(problem)) => {
            eprintln!("kr-conformance: refused, no step was run: {problem}");
            return ExitCode::from(2);
        }
    };
    let path = report::result_path(&evidence);
    let written = serde_json::to_string_pretty(&document)
        .map_err(|error| error.to_string())
        .and_then(|text| std::fs::write(&path, text + "\n").map_err(|error| error.to_string()));
    if let Err(error) = written {
        eprintln!(
            "kr-conformance: the result could not be written to {}: {error}",
            path.display()
        );
        return ExitCode::from(1);
    }
    let summary = &document.summary;
    println!(
        "{} identifiers: {} passed, {} failed, {} known differences only, {} not run; tests {} passed, \
         {} failed, {} known differences, {} ignored, {} not run, {} not built",
        summary.identifiers,
        summary.passed,
        summary.failed,
        summary.known_difference,
        summary.not_run,
        summary.tests.passed,
        summary.tests.failed,
        summary.tests.known_difference,
        summary.tests.ignored,
        summary.tests.not_run,
        summary.tests.not_built
    );
    for known in &document.known_differences {
        println!(
            "known difference ({}): {}: {}; {}",
            known.identifiers.join(", "),
            known.difference.subject,
            known.difference.application,
            known.difference.grid
        );
    }
    for problem in &document.problems {
        println!("problem: {problem}");
    }
    for (identifier, record) in &document.identifiers {
        if record.verdict == report::Verdict::Failed {
            println!("failed: {identifier}");
        }
    }
    for step in &summary.failed_steps {
        let record = &document.steps[step - 1];
        println!(
            "step {step} did not pass: {} (log {})",
            record.command, record.log
        );
        if let Some(observed) = &record.observation {
            if let Some(log) = &observed.log {
                println!("  its log: {log}");
            }
            for program in &observed.programs {
                println!("  could not run {}: {}", program.path, program.file);
            }
        }
    }
    for failure in &document.failures_outside_identifiers {
        println!("failed outside any identifier: {failure}");
    }
    if let Some(terminals) = &document.terminals {
        for terminal in terminals
            .iter()
            .filter(|terminal| terminal.outcome != report::Outcome::Passed)
        {
            println!("not run: {}: {}", terminal.terminal, terminal.reason);
        }
    }
    println!("result: {}", path.display());
    if let Some(line) = summary.failure_line() {
        println!("{line}");
    }
    if let Some(signal) = kr_conformance::tree::interrupted() {
        return ended_by(signal);
    }
    if document.passed() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

#[cfg(test)]
mod tests {
    use super::parse_part;

    /// KR-REQ-29.01, the part about reproducible commands: a part is `<number>/<parts>` with the
    /// number from 1 to the count, and a count of at most `u32::MAX`: a count above is refused.
    #[test]
    fn a_part_count_above_the_largest_u32_is_refused() {
        assert_eq!(parse_part("1/1"), Some((1, 1)));
        assert_eq!(parse_part("3/4294967295"), Some((3, 4_294_967_295)));
        assert_eq!(
            parse_part("4294967295/4294967295"),
            Some((4_294_967_295, 4_294_967_295))
        );
        assert_eq!(parse_part("1/4294967296"), None);
        assert_eq!(parse_part("1/18446744073709551615"), None);
        assert_eq!(parse_part("0/2"), None);
        assert_eq!(parse_part("3/2"), None);
        assert_eq!(parse_part("1"), None);
    }
}
