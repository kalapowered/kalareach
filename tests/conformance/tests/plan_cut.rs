//! The cut of core's plan into the parts of the nightly report. Each platform's plan runs in the parts
//! that the workflow's matrix names, and the cut keeps every part under three quarters of its job's
//! report step, and every step under half of it, by the weights that the plan states. The workspace's
//! tests are cut by the groups of the landing workflow's test division, and the companion's
//! end-to-end tests by engine. The cases read core's real plan and its workflows with the standard
//! library, so they start no program.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use kr_conformance::plan::{self, ApplicationsPlan, Platform, Reading, Step};
use kr_conformance::plan_file::{Plan, Values};

const GROUPS: [&str; 6] = [
    "rust",
    "end-to-end",
    "performance",
    "typescript",
    "applications",
    "phones",
];

/// The package that the macOS plan leaves out, which the landing workflow's Linux job runs.
const LEFT_OUT: &str = "kr-sync-integration";

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

fn read(workflow: &str) -> String {
    fs::read_to_string(repository().join(".github/workflows").join(workflow))
        .unwrap_or_else(|error| panic!("the workflow {workflow}: {error}"))
}

/// The steps that a run of `platform` holds, with the application matrix among them.
fn steps_of(platform: Platform) -> Vec<Step> {
    let plan = Plan::load(&repository(), None).expect("core's plan file");
    let groups: Vec<String> = GROUPS.iter().map(|group| (*group).to_owned()).collect();
    let applications = ApplicationsPlan {
        left_out: Vec::new(),
    };
    plan.steps(
        platform,
        &groups,
        &Values::evidence("/tmp/e"),
        Some(&applications),
    )
}

/// The lines of the job `name` of the conformance workflow.
fn job_text(name: &str) -> String {
    let workflow = read("conformance.yml");
    let lines: Vec<&str> = workflow.lines().collect();
    let Some(start) = lines.iter().position(|line| *line == format!("  {name}:")) else {
        panic!("the conformance workflow has no job {name}");
    };
    let end = lines[start + 1..]
        .iter()
        .position(|line| {
            line.starts_with("  ")
                && !line.starts_with("   ")
                && line.as_bytes().get(2) != Some(&b'#')
        })
        .map_or(lines.len(), |at| start + 1 + at);
    lines[start..end].join("\n")
}

/// How many parts the job's matrix names.
fn parts_of(job: &str) -> usize {
    let line = job
        .lines()
        .find(|line| line.trim_start().starts_with("part: ["))
        .unwrap_or_else(|| panic!("the job's matrix names no parts"));
    line.split(['[', ']'])
        .nth(1)
        .map_or(0, |list| list.split(',').count())
}

/// The limit of the job's report step, in seconds.
fn report_limit(job: &str) -> u64 {
    let lines: Vec<&str> = job.lines().collect();
    let Some(at) = lines
        .iter()
        .position(|line| line.contains("- name: The conformance report"))
    else {
        panic!("the job has no report step");
    };
    let minutes = lines[at + 1..]
        .iter()
        .find_map(|line| line.trim_start().strip_prefix("timeout-minutes: "))
        .unwrap_or_else(|| panic!("the report step has no limit"));
    minutes.trim().parse::<u64>().expect("minutes") * 60
}

/// The packages that each leg of the landing workflow's test divisions names in its `packages` value,
/// by the leg's name.
fn gate_lists() -> BTreeMap<String, BTreeSet<String>> {
    let workflow = read("core-ci.yml");
    let mut lists = BTreeMap::new();
    let mut name = String::new();
    let mut lines = workflow.lines().peekable();
    while let Some(line) = lines.next() {
        if let Some(value) = line.trim_start().strip_prefix("- name: ") {
            value.trim().clone_into(&mut name);
        }
        if line.starts_with("            packages: >-") {
            let mut words: Vec<String> = Vec::new();
            while let Some(next) = lines.peek() {
                if !next.starts_with("              ") {
                    break;
                }
                words.extend(next.split_whitespace().map(str::to_owned));
                lines.next();
            }
            let packages = words
                .chunks(2)
                .map(|pair| {
                    assert_eq!(
                        pair[0], "-p",
                        "the list of {name} holds a word that is no -p"
                    );
                    pair[1].clone()
                })
                .collect();
            lists.insert(name.clone(), packages);
        }
    }
    lists
}

fn after(step: &Step, flag: &str) -> BTreeSet<String> {
    step.command
        .windows(2)
        .filter(|pair| pair[0] == flag)
        .map(|pair| pair[1].clone())
        .collect()
}

fn whole_workspace(step: &Step) -> bool {
    step.command.iter().any(|word| word == "--workspace")
}

fn set(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

/// The workspace's tests in the plan of `platform`: the steps of the Rust group that run tests.
fn workspace_steps(platform: Platform) -> Vec<Step> {
    steps_of(platform)
        .into_iter()
        .filter(|step| step.group == "rust" && !step.setup)
        .collect()
}

/// The Linux plan holds the workspace's tests in the three groups of the landing workflow's Linux
/// division: the controller, the command line with the worker, and the workspace less those, whose
/// step names the other two groups' packages as the ones it leaves out and no package of its own, so
/// that a new package runs in it. The names that the plan leaves out equal the workflow's lists.
#[test]
fn the_linux_plan_cuts_the_workspace_by_the_groups_of_the_gate_division() {
    let lists = gate_lists();
    let (second, third) = (&lists["rust-tests-2"], &lists["rust-tests-3"]);
    assert!(
        !second.is_empty() && !third.is_empty() && second.is_disjoint(third),
        "the gate's two groups: {second:?} and {third:?}"
    );
    let steps = workspace_steps(Platform::Linux);
    assert_eq!(
        steps.len(),
        3,
        "the Linux plan holds the workspace's tests in {} steps, and the gate's division has three groups",
        steps.len()
    );
    let whole: Vec<&Step> = steps.iter().filter(|step| whole_workspace(step)).collect();
    assert_eq!(whole.len(), 1, "one step runs the rest of the workspace");
    let left_out: BTreeSet<String> = second.union(third).cloned().collect();
    assert_eq!(
        after(whole[0], "--exclude"),
        left_out,
        "the step of the rest leaves out the packages of the gate's other two groups"
    );
    assert!(after(whole[0], "-p").is_empty(), "{:?}", whole[0].command);
    let mut named: Vec<BTreeSet<String>> = steps
        .iter()
        .filter(|step| !whole_workspace(step))
        .map(|step| after(step, "-p"))
        .collect();
    named.sort();
    let mut gate = vec![second.clone(), third.clone()];
    gate.sort();
    assert_eq!(named, gate, "the two other steps run the gate's two groups");
}

/// The macOS plan cuts its one long step, the workspace less the controller, the companion's backend
/// and the worker, by the legs of the landing workflow's macOS division: the packages of the first leg
/// besides the controller, those of the second besides the worker, and the rest, whose step names the
/// others as the ones it leaves out. The plan still leaves out the one package that the macOS run
/// leaves out.
#[test]
fn the_macos_plan_cuts_its_long_step_by_the_legs_of_the_gate_division() {
    let lists = gate_lists();
    let first: BTreeSet<String> = lists["macos-tests-1"]
        .difference(&set(&["kr-controller"]))
        .cloned()
        .collect();
    let second: BTreeSet<String> = lists["macos-tests-2"]
        .difference(&set(&["kr-worker"]))
        .cloned()
        .collect();
    assert!(first.len() > 1 && second.len() > 1, "{first:?} {second:?}");
    let steps = workspace_steps(Platform::MacOs);
    assert_eq!(
        steps.len(),
        5,
        "the macOS plan holds the workspace's tests in {} steps",
        steps.len()
    );
    let named: Vec<BTreeSet<String>> = steps
        .iter()
        .filter(|step| !whole_workspace(step))
        .map(|step| after(step, "-p"))
        .collect();
    for wanted in [
        set(&["kr-controller"]),
        set(&["companion-tauri", "kr-worker"]),
        first.clone(),
        second.clone(),
    ] {
        assert!(
            named.contains(&wanted),
            "no macOS step runs exactly {wanted:?}: {named:?}"
        );
    }
    let rest: Vec<&Step> = steps.iter().filter(|step| whole_workspace(step)).collect();
    assert_eq!(rest.len(), 1, "one step runs the rest of the workspace");
    let mut left_out = set(&[LEFT_OUT, "kr-controller", "companion-tauri", "kr-worker"]);
    left_out.extend(first);
    left_out.extend(second);
    assert_eq!(after(rest[0], "--exclude"), left_out);
}

/// The companion's end-to-end tests run in one step for each engine, which together cover the same
/// files, each with a report of its own, and the second engine, which takes longer, weighs more.
#[test]
fn the_companions_end_to_end_tests_run_in_one_step_for_each_engine() {
    let steps = steps_of(Platform::Linux);
    let found: Vec<&Step> = steps
        .iter()
        .filter(|step| matches!(step.reading, Reading::Playwright { .. }))
        .collect();
    assert_eq!(found.len(), 2, "one end-to-end step for each engine");
    let mut engines = BTreeSet::new();
    for step in &found {
        let projects: Vec<&String> = step
            .command
            .iter()
            .filter(|word| word.starts_with("--project="))
            .collect();
        assert_eq!(projects.len(), 1, "{:?}", step.command);
        engines.insert(projects[0].clone());
    }
    assert_eq!(
        engines,
        BTreeSet::from([
            "--project=chromium".to_owned(),
            "--project=webkit".to_owned()
        ])
    );
    assert_ne!(
        found[0].output, found[1].output,
        "each report has its own file"
    );
    assert_eq!(
        found[0].reading.package_cover(),
        found[1].reading.package_cover()
    );
    assert!(
        found[0].weight.is_some() && found[1].weight.is_some(),
        "each end-to-end step states its weight"
    );
    assert!(
        found[1].weight > found[0].weight,
        "the second engine takes longer: {:?} and {:?}",
        found[0].weight,
        found[1].weight
    );
}

/// Each platform's plan runs in the parts that its job's matrix names, which are four on Linux and
/// four on macOS, and every part's steps add up, by the weights, to under three quarters of the
/// job's report step and no step to more than half of it. A step without a weight would be cut by
/// count and not by time.
fn parts_hold(platform: Platform, job: &str, parts: usize) {
    let text = job_text(job);
    assert_eq!(parts_of(&text), parts, "the {job} job's matrix");
    let limit = report_limit(&text);
    let steps = steps_of(platform);
    for step in steps.iter().filter(|step| !step.setup) {
        let Some(weight) = step.weight else {
            panic!(
                "the step `{}` states no weight for {}",
                step.id,
                platform.name()
            );
        };
        assert!(
            weight * 2 <= limit,
            "the step `{}` weighs {weight} s of the report step's {limit} s",
            step.id
        );
    }
    for number in 1..=parts {
        let kept = plan::part_of(steps.clone(), (number, parts));
        let sum: u64 = kept.iter().filter_map(|step| step.weight).sum();
        println!(
            "{} part {number} of {parts}: {sum} s, {:.1} minutes, {:.1} per cent of {} minutes",
            platform.name(),
            sum as f64 / 60.0,
            sum as f64 * 100.0 / limit as f64,
            limit / 60
        );
        for step in &kept {
            println!("    {:>6} s  {}", step.weight.unwrap_or(0), step.id);
        }
        assert!(
            sum * 4 <= limit * 3,
            "{} part {number} of {parts} adds up to {sum} s of the report step's {limit} s",
            platform.name()
        );
    }
}

#[test]
fn the_linux_plan_runs_in_four_parts_that_each_stay_under_three_quarters_of_the_report_step() {
    parts_hold(Platform::Linux, "linux", 4);
}

#[test]
fn the_macos_plan_runs_in_four_parts_that_each_stay_under_three_quarters_of_the_report_step() {
    parts_hold(Platform::MacOs, "macos", 4);
}

/// Every step of a plan runs in exactly one part, the builds that open the plan in every part, and a
/// set-up step in each part that holds a step naming it: nothing that runs today is lost by the cut.
/// The Linux plan opens with the worker's build, which its network step launches in whatever part
/// holds it.
fn nothing_is_lost(platform: Platform, parts: usize) {
    let steps = steps_of(platform);
    let opening: Vec<&Step> = steps
        .iter()
        .take_while(|step| step.reading == Reading::Build)
        .collect();
    assert!(
        !opening.is_empty(),
        "the {} plan opens with no build that every part runs",
        platform.name()
    );
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    for number in 1..=parts {
        for step in plan::part_of(steps.clone(), (number, parts)) {
            *seen.entry(step.id).or_default() += 1;
        }
    }
    for step in &steps {
        let count = seen.get(&step.id).copied().unwrap_or(0);
        if opening.iter().any(|build| build.id == step.id) {
            assert_eq!(count, parts, "the opening build `{}`", step.id);
        } else if step.setup {
            assert!(count >= 1, "the set-up step `{}` runs in no part", step.id);
        } else {
            assert_eq!(count, 1, "the step `{}` runs in {count} parts", step.id);
        }
    }
}

#[test]
fn every_step_of_the_linux_plan_runs_in_exactly_one_of_its_four_parts() {
    assert_eq!(parts_of(&job_text("linux")), 4, "the linux job's matrix");
    nothing_is_lost(Platform::Linux, 4);
}

#[test]
fn every_step_of_the_macos_plan_runs_in_exactly_one_of_its_four_parts() {
    assert_eq!(parts_of(&job_text("macos")), 4, "the macos job's matrix");
    nothing_is_lost(Platform::MacOs, 4);
}
