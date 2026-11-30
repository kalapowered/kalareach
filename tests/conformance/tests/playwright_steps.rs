//! The plan file's `playwright` reading: the reporter words and the output variable that a step
//! must hold so that the report can read what Playwright wrote, and the keys the step takes.

use std::path::{Path, PathBuf};

use kr_conformance::plan::{Platform, Reading, Step};
use kr_conformance::plan_file::{Plan, Values};

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

const HEAD: &str = "repository = 'planted'
groups = ['typescript']
[rust]
manifests = []
[ignored_runs]
held = false
[typescript]
packages = ['apps/companion']
compiler_from = []
skip_directories = []
[unrun]
bench = 'b'
typescript = 't'
";

/// The words of a command that runs the companion's end-to-end tests through its wrapper.
const WRAPPER: &str = "'pnpm', '-C', 'apps/companion', 'e2e'";

/// What the step's `env` holds so that Playwright writes its JSON report to the step's output.
const VARIABLE: &str = "PLAYWRIGHT_JSON_OUTPUT_FILE = '{output}'";

/// A plan with one step that reads Playwright's report: the words after the wrapper, what the
/// step's `env` holds, and further keys.
fn plan(words: &str, env: &str, extra: &str) -> String {
    format!(
        "{HEAD}[[step]]
id = 'e2e'
group = 'typescript'
what = 'the companion end-to-end tests'
platforms = ['linux']
reading = 'playwright'
package = 'apps/companion'
output = '{{evidence}}/conformance/e2e.json'
command = [{WRAPPER}, {words}]
env = {{ {env} }}
{extra}"
    )
}

/// The steps that the plan holds on Linux, or why it was refused.
fn steps_of(text: &str) -> Result<Vec<Step>, String> {
    let plan = Plan::parse(text, &repository()).map_err(|refusal| refusal.0)?;
    Ok(plan.steps(
        Platform::Linux,
        &["typescript".to_owned()],
        &Values::evidence("/tmp/e"),
        None,
    ))
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a step
/// that reads Playwright's report and selects the JSON reporter on its command line, in any of the
/// ways Playwright takes it, and sets `PLAYWRIGHT_JSON_OUTPUT_FILE` to `{output}`, loads; it covers
/// its package unless it names what it covers, and its variable is the step's own output file.
#[test]
fn a_playwright_step_that_selects_the_json_reporter_and_sets_the_output_variable_loads() {
    for words in [
        "'--reporter=json'",
        "'--reporter=list,json'",
        "'--reporter=json,list'",
        "'--reporter', 'json'",
        "'--reporter=html', '--reporter=list,json'",
    ] {
        let steps = steps_of(&plan(words, VARIABLE, ""));
        assert!(steps.is_ok(), "{words}: {:?}", steps.as_ref().err());
        let steps = steps.expect("a plan");
        assert_eq!(
            steps[0].reading,
            Reading::Playwright {
                directory: "apps/companion".to_owned(),
                covers: vec!["apps/companion/**".to_owned()]
            },
            "{words}"
        );
        assert!(
            steps[0].env.contains(&(
                "PLAYWRIGHT_JSON_OUTPUT_FILE".to_owned(),
                "/tmp/e/conformance/e2e.json".to_owned()
            )),
            "{words}: {:?}",
            steps[0].env
        );
    }
    let steps = steps_of(&plan(
        "'--reporter=json'",
        VARIABLE,
        "covers = ['apps/companion/e2e/**']\n",
    ));
    assert!(steps.is_ok(), "{:?}", steps.as_ref().err());
    assert_eq!(
        steps.expect("a plan")[0].reading,
        Reading::Playwright {
            directory: "apps/companion".to_owned(),
            covers: vec!["apps/companion/e2e/**".to_owned()]
        }
    );
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a
/// step that reads Playwright's report and does not select the JSON reporter, whether it names no
/// reporter, names others, names `json` and then others (the last one counts, since a reporter on
/// the command line replaces the configuration's), or names none after the word, is refused, and the
/// refusal names the reporter's option.
#[test]
fn a_playwright_step_whose_command_does_not_select_the_json_reporter_is_refused() {
    for words in [
        "'--workers=1'",
        "'--reporter=list'",
        "'--reporter=html,list'",
        "'--reporter=json', '--reporter=list'",
        "'--reporter=jsonl'",
        "'--workers=1', '--reporter'",
    ] {
        let refusal = steps_of(&plan(words, VARIABLE, "")).expect_err(words);
        assert!(
            refusal.contains("`--reporter`") && refusal.contains("json"),
            "{words}: {refusal}"
        );
    }
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a
/// step that reads Playwright's report and does not set `PLAYWRIGHT_JSON_OUTPUT_FILE` to `{output}`
/// in its `env` is refused, whether the variable is absent, holds another value or is another
/// variable of Playwright's reporter, since only that one wins over the configuration's output file.
#[test]
fn a_playwright_step_that_does_not_set_the_output_variable_to_output_is_refused() {
    for env in [
        "OTHER = '{output}'",
        "PLAYWRIGHT_JSON_OUTPUT_FILE = 'report.json', OTHER = '{output}'",
        "PLAYWRIGHT_JSON_OUTPUT_NAME = '{output}'",
    ] {
        let refusal = steps_of(&plan("'--reporter=json'", env, "")).expect_err(env);
        assert!(
            refusal.contains("PLAYWRIGHT_JSON_OUTPUT_FILE"),
            "{env}: {refusal}"
        );
    }
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a step
/// that reads Playwright's report takes a `package` and no `lane`, and no `config`, since its own
/// command names the configuration it runs with; and a `covers` pattern that the plan's patterns do
/// not have is refused, as for any step that reads a package's tests.
#[test]
fn a_playwright_step_takes_a_package_and_covers_and_no_config_or_lane() {
    let refused = |text: String, words: &str| {
        let refusal = steps_of(&text).expect_err(words);
        assert!(refusal.contains(words), "{words}: {refusal}");
    };
    refused(
        plan("'--reporter=json'", VARIABLE, "").replace("package = 'apps/companion'\n", ""),
        "reads playwright",
    );
    refused(
        plan("'--reporter=json'", VARIABLE, "lane = 'junit'\n"),
        "reads playwright",
    );
    refused(
        plan(
            "'--reporter=json'",
            VARIABLE,
            "config = 'playwright.config.ts'\n",
        ),
        "`config`",
    );
    refused(
        plan("'--reporter=json'", VARIABLE, "covers = []\n"),
        "`covers`",
    );
    refused(
        plan(
            "'--reporter=json'",
            VARIABLE,
            "covers = ['apps/companion/e2e/*.spec.*']\n",
        ),
        "more than one `*`",
    );
}
