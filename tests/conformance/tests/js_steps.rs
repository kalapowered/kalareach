//! The plan file's keys for a step that reads a package's tests with Vitest: `config`, which a
//! reproduction command passes, and `covers`, the files whose tests the step's configuration runs.

use std::path::{Path, PathBuf};

use kr_conformance::plan::{Platform, Reading};
use kr_conformance::plan_file::Plan;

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

fn step(extra: &str) -> String {
    format!(
        "{HEAD}[[step]]
id = 'web'
group = 'typescript'
what = 'the companion tests'
platforms = ['linux']
reading = 'vitest'
package = 'apps/companion'
output = '{{evidence}}/conformance/web.json'
command = ['pnpm', '--dir', 'apps/companion', 'run', 'test', '--outputFile.json={{output}}']
{extra}"
    )
}

/// What the plan's one step reads: its package, config and covers.
fn read(extra: &str) -> (String, Option<String>, Vec<String>) {
    let plan = Plan::parse(&step(extra), &repository()).expect("the plan loads");
    let steps = plan.steps(
        Platform::Linux,
        &["typescript".to_owned()],
        &kr_conformance::plan_file::Values::evidence("/tmp/e"),
        None,
    );
    match &steps[0].reading {
        Reading::Vitest {
            directory,
            config,
            covers,
        } => (directory.clone(), config.clone(), covers.clone()),
        other => panic!("{other:?}"),
    }
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a step
/// that names no `config` and no `covers` has no configuration to pass and covers its package, and
/// the keys it names are the ones it reads.
#[test]
fn a_vitest_step_covers_its_package_unless_it_names_what_it_covers() {
    assert_eq!(
        read(""),
        (
            "apps/companion".to_owned(),
            None,
            vec!["apps/companion/**".to_owned()]
        )
    );
    let (_, config, covers) = read(
        "config = 'vitest.config.ts'\ncovers = ['apps/companion/src/**', 'apps/companion/test/*.ts']\n",
    );
    assert_eq!(config.as_deref(), Some("vitest.config.ts"));
    assert_eq!(
        covers,
        ["apps/companion/src/**", "apps/companion/test/*.ts"]
    );
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: core's
/// own plan names no `config` on any Vitest step and a `covers` on none but the companion's, so each
/// of the others reads as it did before the keys.
#[test]
fn core_plan_names_neither_key_on_a_vitest_step_besides_the_companions_covers() {
    let plan = Plan::load(&repository(), None).expect("core's plan file");
    let mut seen = 0;
    for step in plan.steps(
        Platform::Linux,
        &plan.all_groups(),
        &kr_conformance::plan_file::Values::evidence("/tmp/e"),
        None,
    ) {
        if let Reading::Vitest {
            directory,
            config,
            covers,
        } = &step.reading
        {
            seen += 1;
            assert_eq!(config, &None, "{directory}");
            if directory != "apps/companion" {
                assert_eq!(covers, &[format!("{directory}/**")], "{directory}");
            }
        }
    }
    assert!(seen >= 3, "{seen}");
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a
/// `config` that is not the relative path of an existing file of the package, a `covers` pattern that
/// is empty, absolute or holds `..`, a backslash or a pattern character the plan's patterns do not
/// have, and either key on a step of another reading are refused with the key's name.
#[test]
fn a_config_or_covers_that_names_nothing_usable_is_refused() {
    let refused = |extra: &str, words: &str| {
        let refusal = Plan::parse(&step(extra), &repository()).expect_err(extra);
        assert!(refusal.0.contains(words), "{extra}: {refusal:?}");
    };
    refused("config = '/etc/vitest.config.ts'\n", "`config`");
    refused("config = '../vitest.config.ts'\n", "`config`");
    refused("config = 'missing.config.ts'\n", "`config`");
    refused("covers = []\n", "`covers`");
    refused("covers = ['']\n", "`covers`");
    refused("covers = ['/apps/**']\n", "`covers`");
    refused("covers = ['apps/../**']\n", "`covers`");
    refused("covers = ['apps\\\\companion/**']\n", "`covers`");
    refused("covers = ['apps/companion/src/[a].ts']\n", "`covers`");
    let cargo = format!(
        "{HEAD}[[step]]\nid = 'one'\ngroup = 'typescript'\nwhat = 'w'\nplatforms = ['linux']\nreading = 'cargo'\ncommand = ['cargo', 'test']\n"
    );
    for key in ["config = 'x'\n", "covers = ['x/**']\n"] {
        let refusal = Plan::parse(&format!("{cargo}{key}"), &repository()).expect_err(key);
        assert!(refusal.0.contains("takes no"), "{key}: {refusal:?}");
    }
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a
/// `config` is checked as the plan file gives it before the package's path is put in front of it, so an
/// absolute `config` whose text after the package's path names a file that exists is refused all the
/// same: the reproduction command would pass the absolute path.
#[test]
fn an_absolute_config_is_refused_though_the_file_it_names_inside_the_package_exists() {
    assert!(
        repository()
            .join("apps/companion/vitest.config.ts")
            .is_file()
    );
    for config in ["/vitest.config.ts", "//vitest.config.ts"] {
        let extra = format!("config = '{config}'\n");
        let refusal = Plan::parse(&step(&extra), &repository()).expect_err(config);
        assert!(
            refusal.0.contains("`config`") && refusal.0.contains("is not a relative path"),
            "{config}: {refusal:?}"
        );
    }
    // The relative path of the same file is read.
    assert_eq!(
        read("config = 'vitest.config.ts'\n").1.as_deref(),
        Some("vitest.config.ts")
    );
}

/// KR-REQ-29.01, the part about results mapped to acceptance IDs with reproducible commands: a
/// `covers` pattern whose path component holds two `*` is refused, since the pattern matches a
/// component by its text up to the first `*` and after it, and such a pattern would match no file; a
/// component with one `*` and the component `**` are read.
#[test]
fn a_covers_component_with_two_stars_is_refused() {
    for pattern in [
        "apps/companion/src/*.test.*",
        "apps/companion/src/**x",
        "apps/companion/**/**.ts",
        "apps/*/*x*",
    ] {
        let extra = format!("covers = ['{pattern}']\n");
        let refusal = Plan::parse(&step(&extra), &repository()).expect_err(pattern);
        assert!(
            refusal.0.contains("`covers`") && refusal.0.contains("more than one `*`"),
            "{pattern}: {refusal:?}"
        );
    }
    // Each pattern that must be read is parsed on its own, so a refusal fails an assertion here and
    // names the pattern, and not the helper that reads the plan.
    for pattern in [
        "apps/companion/src/*.test.ts",
        "apps/companion/**",
        "apps/*/x",
    ] {
        let extra = format!("covers = ['{pattern}']\n");
        let result = Plan::parse(&step(&extra), &repository());
        assert!(result.is_ok(), "{pattern}: {:?}", result.err());
    }
    let (_, _, covers) =
        read("covers = ['apps/companion/src/*.test.ts', 'apps/companion/**', 'apps/*/x']\n");
    assert_eq!(covers.len(), 3);
}
