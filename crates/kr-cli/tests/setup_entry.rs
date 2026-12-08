//! `kr setup` through the built program: what the entry refuses before a release is admitted to a
//! store.
//!
//! Each case works in a host tree of its own, whose home folder, state root and store lie inside the
//! case's own temporary folder, and runs the `kr` of a package manager's prefix, which a first
//! command would admit to the store. The `kr` has one empty folder as its whole search path, so
//! that no program of the machine can be reached from it.

// The host and the releases come from the update suite's harness, which this file uses a part of.
#![allow(dead_code, unused_imports)]
#![cfg(unix)]

#[path = "support/root_namespace.rs"]
mod root_namespace;
mod stored_formats;
mod support;
#[path = "../../kr-controller/tests/teardown/mod.rs"]
mod teardown;

include!("support/update_harness.rs");

/// What a command said, on standard error and on standard output.
fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    )
}

/// A host tree with nothing at the store's place, and the `kr` that a package manager put in its
/// prefix: the program that the entry would admit to the store on its first command. The person's
/// home and working folders stand in the tree from the start, so that a listing taken before a run
/// does not differ from one taken after it by the folders that the run's environment makes.
struct Prefixed {
    host: Host,
    kr: PathBuf,
    search: PathBuf,
    home: PathBuf,
}

impl Prefixed {
    fn new() -> Self {
        let host = Host::bare();
        let home = StartedEnvironment::within(host.tree.root())
            .home()
            .to_path_buf();
        let release = Assembled::at_this_level("0.1.0+aaaaaaaaaaaa", 1);
        let tree = host
            .scratch("Cellar")
            .join("kalareach")
            .join(release.name().as_str())
            .join("libexec");
        release.write(&tree);
        start_each_once(&tree);
        let kr = tree.join("bin").join(Program::Kr.file_name());
        let search = host.scratch("search");
        Self {
            host,
            kr,
            search,
            home,
        }
    }

    /// Runs `program` with `arguments` as the case's person, with the empty folder as the whole
    /// search path, and ends it at five minutes.
    fn run(&self, program: &Path, arguments: &[&str]) -> Output {
        let child = self
            .host
            .command(program, arguments)
            .env("HOME", &self.home)
            .env("PATH", &self.search)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the program starts");
        finish_within(child, Duration::from_secs(300))
    }
}

/// the order of the refusal: where the account is number 0 (a user namespace that `bwrap` makes,
/// with a process namespace of its own), the built `kr` of a package manager's prefix refuses
/// `setup` with its sentence, no release is admitted and nothing is made under the case's tree. It
/// fails where the namespaces cannot be made, and never passes without a run. The job runs its test
/// program directly, since a namespace made inside another namespace form may be refused.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "needs `bwrap` and a user namespace that this account may create through it, which some Linux distributions deny an unprivileged account by default; run it with --ignored --exact where one is allowed"]
fn setup_is_refused_as_root_before_a_release_is_admitted_where_the_account_maps_to_root() {
    root_namespace::require();
    let world = Prefixed::new();
    let before = root_namespace::listing(world.host.tree.root());
    let kr = world.kr.display().to_string();
    let arguments = root_namespace::arguments(&kr, &["setup", "--yes"]);
    let refused = world.run(Path::new(root_namespace::BWRAP), &arguments);
    assert_eq!(
        root_namespace::listing(world.host.tree.root()),
        before,
        "nothing was made before the refusal: {}",
        text(&refused)
    );
    assert!(!world.host.store.is_store(), "no release was admitted");
    assert!(!refused.status.success(), "{}", text(&refused));
    assert!(
        text(&refused).contains("does not run as root"),
        "{}",
        text(&refused)
    );
}

/// `setup --json` without `--yes` is refused from its arguments alone, in the form the caller asked
/// for: the built `kr` of a package manager's prefix says so, no release is admitted and nothing is
/// made under the case's tree.
#[test]
fn setup_with_json_and_without_yes_is_refused_before_a_release_is_admitted() {
    let world = Prefixed::new();
    let before = root_namespace::listing(world.host.tree.root());
    let refused = world.run(&world.kr, &["--json", "setup"]);
    assert!(!refused.status.success(), "{}", text(&refused));
    assert!(
        text(&refused).contains("--json needs --yes"),
        "{}",
        text(&refused)
    );
    assert_eq!(
        root_namespace::listing(world.host.tree.root()),
        before,
        "nothing was made before the refusal: {}",
        text(&refused)
    );
    assert!(!world.host.store.is_store(), "no release was admitted");
}
