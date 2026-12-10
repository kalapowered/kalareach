//! The WebView boundary, read from the files that actually configure it.
//!
//! Section 13 states the boundary as a list of rules, and each one is a fact about a file in this
//! crate: the content-security policy in `tauri.conf.json`, the capability grants in
//! `capabilities/default.json`, the command list in the crate's own source. These tests read those
//! files rather than a copy of what they should say, so a change that widens the boundary fails
//! here instead of shipping.

use std::path::{Path, PathBuf};

use companion_tauri::commands::{NAMED_COMMANDS, NATIVE_METHODS, SESSION_BOUND_COMMANDS};

fn crate_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read(path: &Path) -> serde_json::Value {
    let text = std::fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("{} could not be read: {error}", path.display()));
    serde_json::from_str(&text)
        .unwrap_or_else(|error| panic!("{} is not valid JSON: {error}", path.display()))
}

fn configuration() -> serde_json::Value {
    read(&crate_root().join("tauri.conf.json"))
}

fn capabilities() -> serde_json::Value {
    read(&crate_root().join("capabilities/default.json"))
}

/// The policy, as a map from directive to its sources.
fn policy() -> std::collections::BTreeMap<String, Vec<String>> {
    let configuration = configuration();
    let csp = configuration["app"]["security"]["csp"]
        .as_str()
        .expect("the application declares a content-security policy");
    csp.split(';')
        .filter_map(|directive| {
            let mut words = directive.split_whitespace();
            let name = words.next()?;
            Some((
                name.to_owned(),
                words.map(std::borrow::ToOwned::to_owned).collect(),
            ))
        })
        .collect()
}

/// KR-REQ-13.21: the application's interface is bundled with it, never loaded from anywhere.
#[test]
fn the_interface_is_bundled_rather_than_fetched() {
    let configuration = configuration();
    let dist = configuration["build"]["frontendDist"]
        .as_str()
        .expect("the build names where the interface comes from");
    assert!(
        !dist.starts_with("http"),
        "a built application loads its interface from the bundle, not from a service"
    );
    assert_eq!(dist, "../dist");
}

/// KR-REQ-13.21: the content-security policy allows no remote script.
#[test]
fn no_script_may_come_from_anywhere_but_the_bundle() {
    let policy = policy();
    let scripts = policy
        .get("script-src")
        .expect("the policy names where scripts may come from");
    assert_eq!(scripts, &vec!["'self'".to_owned()]);
}

/// KR-REQ-13.21: the policy permits no `unsafe-eval` and no source it does not name.
#[test]
fn the_policy_permits_no_evaluation_and_no_default_source() {
    let policy = policy();
    assert_eq!(
        policy.get("default-src"),
        Some(&vec!["'none'".to_owned()]),
        "nothing is permitted unless a directive names it"
    );
    for (directive, sources) in &policy {
        assert!(
            !sources.iter().any(|source| source == "'unsafe-eval'"),
            "{directive} permits evaluation"
        );
        assert!(
            !sources.iter().any(|source| source == "*"),
            "{directive} permits anything"
        );
    }
}

#[test]
fn nothing_may_be_embedded_framed_or_navigated_away() {
    let policy = policy();
    for directive in ["object-src", "frame-src", "child-src", "form-action"] {
        assert_eq!(
            policy.get(directive),
            Some(&vec!["'none'".to_owned()]),
            "{directive} should permit nothing"
        );
    }
    assert_eq!(policy.get("base-uri"), Some(&vec!["'none'".to_owned()]));
    assert_eq!(
        policy.get("frame-ancestors"),
        Some(&vec!["'none'".to_owned()])
    );
}

#[test]
fn an_image_may_come_only_from_the_bundle_or_from_bytes_the_application_produced() {
    let policy = policy();
    let images = policy
        .get("img-src")
        .expect("the policy names where images may come from");
    for source in images {
        assert!(
            matches!(source.as_str(), "'self'" | "data:" | "blob:"),
            "img-src permits {source}, which is not the bundle or this application's own bytes"
        );
    }
    assert!(
        !images.iter().any(|source| source.starts_with("http")),
        "an image is never fetched from a remote origin by the page"
    );
}

/// KR-REQ-10.01: the WebView connects to nothing but the application's own IPC channel.
#[test]
fn nothing_connects_anywhere_but_the_applications_own_channel() {
    let policy = policy();
    let connect = policy
        .get("connect-src")
        .expect("the policy names what the page may connect to");
    for source in connect {
        assert!(
            matches!(source.as_str(), "'self'" | "ipc:" | "http://ipc.localhost"),
            "connect-src permits {source}, which is not this application's own channel"
        );
    }
}

/// KR-REQ-10.01: the WebView holds no shell, filesystem or general network capability.
/// KR-REQ-13.21: the web view is granted no shell execution, no filesystem paths and no general
/// network access.
#[test]
fn the_capabilities_grant_no_shell_no_filesystem_and_no_general_http() {
    let capabilities = capabilities();
    let granted: Vec<String> = capabilities["permissions"]
        .as_array()
        .expect("the capability file lists its permissions")
        .iter()
        .map(|permission| match permission {
            serde_json::Value::String(name) => name.clone(),
            other => other["identifier"]
                .as_str()
                .expect("a permission names itself")
                .to_owned(),
        })
        .collect();

    // The pasteboard is read in native code, where an invitation's text stays, so the page is
    // granted no clipboard permission at all.
    for forbidden in [
        "shell:",
        "fs:",
        "http:",
        "process:",
        "os:",
        "clipboard-manager:",
    ] {
        assert!(
            !granted.iter().any(|name| name.starts_with(forbidden)),
            "the interface is granted {forbidden}, which the boundary does not permit"
        );
    }
    assert!(
        !granted.iter().any(|name| name == "core:default"),
        "the core default set includes emitting events, which is more than the interface needs"
    );
    assert!(
        !granted
            .iter()
            .any(|name| name.starts_with("core:event:allow-emit")),
        "an event the page can emit is an event it can use to tell the backend something happened"
    );
    assert!(
        granted.iter().any(|name| name == "core:event:allow-listen"),
        "the interface listens for the host's events"
    );
    assert!(
        granted.iter().any(|name| name == "dialog:allow-save"),
        "an export needs the platform's own save dialog"
    );
}

/// Section 13: external links require a user action and approved schemes. The page opens nothing
/// itself: no opener command is granted to it, on any platform, so a script in the page cannot
/// hand the system browser an address. A link opens through `open_external`, which applies the
/// application's own scheme list, and the sign-in opens the browser from the backend alone.
#[test]
fn the_page_opens_nothing_itself_and_a_link_goes_through_the_scheme_policy() {
    for (file, capabilities) in [
        ("default.json", capabilities()),
        ("mobile.json", mobile_capabilities()),
    ] {
        let granted = granted(&capabilities);
        assert!(
            !granted.iter().any(|name| name.starts_with("opener:")),
            "{file} lets the page open an address itself: {granted:?}"
        );
        assert!(
            !granted
                .iter()
                .any(|name| name.starts_with("companion-platform:")),
            "{file} lets the page reach the platform plugin's native methods: {granted:?}"
        );
    }
    assert_eq!(
        companion_tauri::links::APPROVED_SCHEMES,
        ["https", "mailto"]
    );
    assert!(
        NAMED_COMMANDS
            .iter()
            .any(|(command, method)| *command == "open_external" && method.is_none()),
        "a link the person follows still opens, through the scheme policy"
    );
}

/// KR-REQ-17.19: the account's commands are the application's own, and none of them is a host
/// method or takes an address from the page. Deleting the account is six of them: what it would
/// do, the emailed code, the confirmation, how the removal goes, giving up on a confirmation that
/// has no answer, and the page saying it has shown the result. The services line is one more: which
/// managed services the application holds a client of, which asks no service.
#[test]
fn the_account_is_reached_through_its_named_commands() {
    let account: Vec<&str> = NAMED_COMMANDS
        .iter()
        .filter(|(command, _)| command.starts_with("account_"))
        .map(|(command, method)| {
            assert!(method.is_none(), "{command} is not a host method");
            *command
        })
        .collect();
    assert_eq!(
        account,
        [
            "account_status",
            "account_sign_in",
            "account_sign_in_for_recovery",
            "account_sign_in_cancel",
            "account_sign_out",
            "account_usage",
            "account_machines",
            "account_machine_remove",
            "account_services",
            "account_deletion_view",
            "account_deletion_send_code",
            "account_deletion_confirm",
            "account_deletion_status",
            "account_deletion_hide",
            "account_deletion_result_shown"
        ]
    );
}

#[test]
fn the_asset_protocol_is_off_and_the_bridge_is_not_a_global() {
    let configuration = configuration();
    assert_eq!(
        configuration["app"]["security"]["assetProtocol"]["enable"],
        serde_json::Value::Bool(false),
        "there is no protocol that turns a path into a readable URL"
    );
    // Freezing `Object.prototype` is stated, and stated false. The terminal library writes
    // `toString` onto one of its own namespace objects while it is being evaluated, and an
    // inherited property that has been frozen makes that assignment throw, which leaves the
    // window empty. The page loads no script it did not ship, so the setting is named here rather
    // than left to a default that a later version could flip.
    assert_eq!(
        configuration["app"]["security"]["freezePrototype"],
        serde_json::Value::Bool(false),
        "the setting is stated, because the terminal library cannot run under a frozen prototype"
    );
    assert_eq!(
        configuration["app"]["withGlobalTauri"],
        serde_json::Value::Bool(false),
        "the command bridge is not a global the page can reach without importing it"
    );
}

/// KR-REQ-13.21: the page can call only the commands this crate names.
#[test]
fn every_command_the_page_can_call_is_one_this_crate_names() {
    // The handler list is generated from the same names, so this is the list as data: a command
    // that exists without an entry here, or an entry without a command, is a boundary that two
    // files disagree about.
    let named: Vec<&str> = NAMED_COMMANDS.iter().map(|(command, _)| *command).collect();
    let source = std::fs::read_to_string(crate_root().join("src/commands.rs"))
        .expect("the command module is readable");
    let handlers = source
        .split("tauri::generate_handler![")
        .nth(1)
        .and_then(|rest| rest.split(']').next())
        .expect("the handler list is generated in this module");
    let registered: Vec<String> = handlers
        .split(',')
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .collect();

    for command in &named {
        assert!(
            registered.iter().any(|name| name == command),
            "{command} is named but not registered"
        );
    }
    for command in &registered {
        assert!(
            named.iter().any(|name| name == command),
            "{command} is registered but not named"
        );
    }
}

/// The stems a command name may not carry: each reads as a general way to run, read, write or
/// call something the page chooses.
const GENERAL_STEMS: [&str; 7] = [
    "exec",
    "shell",
    "spawn",
    "eval",
    "read_file",
    "write_file",
    "invoke",
];

/// The first command in `table` whose name carries a general stem, with that stem.
///
/// A command is exempt only where the table maps it to a protocol method and the name spells that
/// method's wire name (`plugin_action_invoke` and `plugin.action.invoke`). The daemon serves such a
/// method only under its own preconditions: an action that is registered, under the actor's grant,
/// its effect class, the revisions and the input, draft and request preconditions. A name that merely
/// resembles an exempt one, or a command that performs no such method, is refused.
fn first_general_command<'a>(
    table: &[(&'a str, Option<kr_protocol::method::Method>)],
) -> Option<(&'a str, &'static str)> {
    for (command, method) in table {
        if method.is_some_and(|method| method.as_str().replace('.', "_") == *command) {
            continue;
        }
        let lowered = command.to_ascii_lowercase();
        if let Some(stem) = GENERAL_STEMS
            .into_iter()
            .find(|stem| lowered.contains(*stem))
        {
            return Some((command, stem));
        }
    }
    None
}

#[test]
fn no_command_is_a_shell_a_path_or_a_method_the_page_chooses() {
    if let Some((command, stem)) = first_general_command(NAMED_COMMANDS) {
        panic!("{command} reads as a general {stem}");
    }
}

/// The exemption cannot widen without this failing: a stem in a command's name is refused unless
/// the command performs the method whose wire name it spells.
#[test]
fn a_stem_in_a_command_name_is_refused_unless_the_command_performs_the_method_it_spells() {
    use kr_protocol::method::Method;

    // The two commands that spell their method are the only ones let through.
    assert_eq!(
        first_general_command(&[
            ("shell_launch", Some(Method::ShellLaunch)),
            ("plugin_action_invoke", Some(Method::PluginActionInvoke)),
        ]),
        None
    );
    // A stem with no method behind it is refused, whatever the name.
    assert_eq!(
        first_general_command(&[("run_exec", None)]),
        Some(("run_exec", "exec"))
    );
    // So is the name of an exempt command that performs nothing, or another method.
    assert_eq!(
        first_general_command(&[("plugin_action_invoke", None)]),
        Some(("plugin_action_invoke", "invoke"))
    );
    assert_eq!(
        first_general_command(&[("shell_launch", Some(Method::SessionRead))]),
        Some(("shell_launch", "shell"))
    );
    // A command that performs the exempt method under a different name does not spell it.
    assert_eq!(
        first_general_command(&[("agent_invoke", Some(Method::PluginActionInvoke))]),
        Some(("agent_invoke", "invoke"))
    );
}

/* ---- The mobile targets ---------------------------------------------------------------------
 *
 * A phone is the same boundary as a desktop window with one addition: the file picker, which is
 * how a WebView reaches the camera, the photo library and the file browser on both platforms. The
 * tests below hold the mobile capability to that addition and nothing else, and hold the mobile
 * bundle blocks to naming a platform floor without inventing an identity only a release can have.
 */

fn mobile_capabilities() -> serde_json::Value {
    read(&crate_root().join("capabilities/mobile.json"))
}

/// The permissions a capability file grants, whether each is named plainly or with a scope.
fn granted(capabilities: &serde_json::Value) -> Vec<String> {
    capabilities["permissions"]
        .as_array()
        .expect("the capability file lists its permissions")
        .iter()
        .map(|permission| match permission {
            serde_json::Value::String(name) => name.clone(),
            other => other["identifier"]
                .as_str()
                .expect("a permission names itself")
                .to_owned(),
        })
        .collect()
}

#[test]
fn the_mobile_capability_applies_only_to_the_two_mobile_platforms() {
    let capabilities = mobile_capabilities();
    let platforms: Vec<String> = capabilities["platforms"]
        .as_array()
        .expect("a capability that is not for every platform names the ones it is for")
        .iter()
        .map(|platform| platform.as_str().expect("a platform name").to_owned())
        .collect();
    assert_eq!(platforms, vec!["iOS".to_owned(), "android".to_owned()]);
    assert_eq!(
        capabilities["windows"],
        serde_json::json!(["main"]),
        "the grant is to the application's own window and to no other"
    );
    assert_eq!(
        capabilities["local"],
        serde_json::Value::Bool(true),
        "the grant is to the bundled interface, never to remote content"
    );
}

/// KR-REQ-13.08: a phone is granted what every platform is granted, from a capability that names no
/// platform, and one addition of its own: the platform's file picker. The addition reaches no
/// shell, filesystem, network, process or event emission.
#[test]
fn the_mobile_capability_is_no_wider_than_the_desktop_one() {
    let common = capabilities();
    assert!(
        common["platforms"].is_null(),
        "the common grant is every platform's, the phones' included"
    );
    let mobile = granted(&mobile_capabilities());
    assert!(
        mobile.iter().all(|name| !granted(&common).contains(name)),
        "the mobile capability holds only what the common grant does not"
    );

    for forbidden in ["shell:", "fs:", "http:", "process:", "os:"] {
        assert!(
            !mobile.iter().any(|name| name.starts_with(forbidden)),
            "the mobile interface is granted {forbidden}, which the boundary does not permit"
        );
    }
    assert!(
        !mobile.iter().any(|name| name == "core:default"),
        "the core default set includes emitting events, which is more than a phone needs either"
    );
    assert!(
        !mobile
            .iter()
            .any(|name| name.starts_with("core:event:allow-emit")),
        "a page that can emit an event can tell the backend something happened that did not"
    );
    // The one addition, and the reason for the file: a picker is the platform's own camera, photo
    // library and file browser, and it hands the page what the person chose rather than a path.
    assert_eq!(
        mobile,
        vec!["dialog:allow-open".to_owned()],
        "the mobile grant is the file picker and nothing else"
    );
}

#[test]
fn back_needs_no_app_listener_grant() {
    assert!(!crate_root().join("capabilities/android.json").exists());
    for capability in [capabilities(), mobile_capabilities()] {
        assert!(
            granted(&capability)
                .iter()
                .all(|grant| !grant.starts_with("core:app:"))
        );
    }
}

/// KR-REQ-13.08: every platform's build carries the one bundled interface; no platform points it
/// somewhere else.
#[test]
fn the_mobile_builds_carry_the_interface_in_the_bundle() {
    let configuration = configuration();
    // The same fact the desktop build states, restated for the phones: section 13 forbids a
    // production application loading its own code from the managed service, and the one place
    // that could happen is the configuration that says where the interface comes from.
    let dist = configuration["build"]["frontendDist"]
        .as_str()
        .expect("the build names where the interface comes from");
    assert!(!dist.starts_with("http"));
    for platform in ["iOS", "android"] {
        let block = &configuration["bundle"][platform];
        assert!(
            block.is_object(),
            "the {platform} bundle block states this build's platform floor"
        );
        assert!(
            block["frontendDist"].is_null(),
            "no platform may point the interface somewhere else"
        );
    }
}

#[test]
fn the_mobile_bundle_names_a_platform_floor_and_no_release_identity() {
    let configuration = configuration();
    assert_eq!(
        configuration["bundle"]["iOS"]["minimumSystemVersion"],
        serde_json::json!("17.0")
    );
    assert_eq!(
        configuration["bundle"]["android"]["minSdkVersion"],
        serde_json::json!(29)
    );
    // A signing identity, a development team and a provisioning profile are not stated in the
    // Tauri configuration: inventing one here would produce a build that looks signed and is not.
    // The one thing the repository does name is the Apple team, once, in the iOS project, which the
    // identifier test below holds; the certificate and the profile belong to whoever signs.
    for invented in [
        "developmentTeam",
        "provisioningProfile",
        "signingIdentity",
        "certificate",
    ] {
        assert!(
            configuration["bundle"]["iOS"][invented].is_null(),
            "the iOS bundle block states {invented}, which is a release decision"
        );
        assert!(
            configuration["bundle"]["android"][invented].is_null(),
            "the Android bundle block states {invented}, which is a release decision"
        );
    }
}

#[test]
fn first_start_setup_has_two_commands_of_its_own_and_reads_the_capability_records() {
    // Setup's own commands read the identity a grant would be filed under and open a settings pane
    // by name; the capability records it shows are read through a named command of the host's. No
    // command of its own grants a permission, writes a setting or opens an address the page chose.
    // The description card on the same screen reaches the host through the four commands of the
    // next test.
    let named: Vec<&str> = NAMED_COMMANDS.iter().map(|(command, _)| *command).collect();
    let (setup, plugin): (Vec<_>, Vec<_>) = named
        .iter()
        .filter(|command| command.starts_with("setup_"))
        .copied()
        .partition(|command| matches!(*command, "setup_identity" | "setup_open_settings"));
    assert_eq!(
        plugin,
        ["setup_list", "setup_ask", "setup_finish", "setup_cancel"]
    );
    assert_eq!(
        setup,
        ["setup_identity", "setup_open_settings"],
        "setup's own commands are exactly these two"
    );
    assert!(
        named.contains(&"environment_capabilities"),
        "the assistant reads the capability records through a named command"
    );
    for (command, method) in NAMED_COMMANDS {
        if *command == "environment_capabilities" {
            assert_eq!(
                *method,
                Some(kr_protocol::method::Method::EnvironmentCapabilities),
                "the capabilities command performs one operation and names it"
            );
        }
        if *command == "environment_capabilities_check" {
            assert_eq!(
                *method,
                Some(kr_protocol::method::Method::EnvironmentCapabilitiesCheck),
                "the checks command performs one operation and names it"
            );
        }
        if command.starts_with("setup_") {
            assert_eq!(
                *method, None,
                "{command} is this application's own, not a protocol operation"
            );
        }
    }
}

/// KR-REQ-13.10 and KR-REQ-22.01: a session's description is read through one named command, and
/// the host's description setup through three more, and each performs the one method it names.
/// None of them is a way to choose a model, supply a prompt or fetch from an address: the
/// description reads take a session or nothing, and the two writes are the two settings an owner
/// has and the start or cancel of the fetch the host itself selected (the parameters' own tests
/// refuse a field their methods do not declare).
#[test]
fn session_descriptions_are_reached_through_four_named_commands_and_no_more() {
    use kr_protocol::method::Method;

    let expected = [
        ("session_describe", Method::SessionDescribe),
        ("description_setup", Method::DescriptionSetup),
        ("description_configure", Method::DescriptionConfigure),
        ("description_download", Method::DescriptionDownload),
    ];
    // The commands that perform one of the four methods, whatever they are called, and the commands
    // whose names are about descriptions, are the same four.
    let performing: Vec<&str> = NAMED_COMMANDS
        .iter()
        .filter(|(_, method)| expected.iter().any(|(_, wanted)| *method == Some(*wanted)))
        .map(|(command, _)| *command)
        .chain(
            NATIVE_METHODS
                .iter()
                .filter(|(_, methods)| {
                    methods
                        .iter()
                        .any(|method| expected.iter().any(|(_, wanted)| method == wanted))
                })
                .map(|(command, _)| *command),
        )
        .collect();
    let named_for_descriptions: Vec<&str> = NAMED_COMMANDS
        .iter()
        .map(|(command, _)| *command)
        .filter(|command| command.contains("describ") || command.contains("description"))
        .collect();
    let four: Vec<&str> = expected.iter().map(|(command, _)| *command).collect();
    assert_eq!(
        performing, four,
        "only these four commands perform a description method"
    );
    assert_eq!(
        named_for_descriptions, four,
        "descriptions are reached through these four commands and no others"
    );
    for (command, method) in expected {
        let named = NAMED_COMMANDS
            .iter()
            .find(|(name, _)| *name == command)
            .expect("the command is named");
        assert_eq!(
            named.1,
            Some(method),
            "{command} performs one operation and names it"
        );
    }
}

/// KR-REQ-13.11: the host's saved launch commands are reached through three named commands, each
/// of which performs the one method it names, and through no other: a name, a program and
/// arguments, and the revision of the list the person saw, never a path or another method.
#[test]
fn the_saved_launch_commands_are_reached_through_three_named_commands_and_no_more() {
    use kr_protocol::method::Method;

    let expected = [
        ("launch_commands_list", Method::ShellLaunchCommandsList),
        ("launch_commands_save", Method::ShellLaunchCommandsSave),
        ("launch_commands_remove", Method::ShellLaunchCommandsRemove),
    ];
    let performing: Vec<&str> = NAMED_COMMANDS
        .iter()
        .filter(|(_, method)| expected.iter().any(|(_, wanted)| *method == Some(*wanted)))
        .map(|(command, _)| *command)
        .chain(
            NATIVE_METHODS
                .iter()
                .filter(|(_, methods)| {
                    methods
                        .iter()
                        .any(|method| expected.iter().any(|(_, wanted)| method == wanted))
                })
                .map(|(command, _)| *command),
        )
        .collect();
    let named_for_them: Vec<&str> = NAMED_COMMANDS
        .iter()
        .map(|(command, _)| *command)
        .filter(|command| command.starts_with("launch_commands"))
        .collect();
    let three: Vec<&str> = expected.iter().map(|(command, _)| *command).collect();
    assert_eq!(
        performing, three,
        "only these three commands perform a saved launch command method"
    );
    assert_eq!(
        named_for_them, three,
        "the saved launch commands are reached through these three commands and no others"
    );
    for (command, method) in expected {
        let named = NAMED_COMMANDS
            .iter()
            .find(|(name, _)| *name == command)
            .expect("the command is named");
        assert_eq!(
            named.1,
            Some(method),
            "{command} performs one operation and names it"
        );
    }
}

#[test]
fn a_settings_pane_is_opened_by_name_and_never_by_an_address_the_page_supplies() {
    for pane in companion_tauri::setup::settings::PANES {
        assert!(
            !pane.id.contains(':') && !pane.id.contains('/'),
            "{} reads as an address rather than a name",
            pane.id
        );
    }
    assert!(
        companion_tauri::setup::settings::pane(
            "x-apple.systempreferences:com.apple.preference.security"
        )
        .is_none(),
        "an address is not a pane name"
    );
    assert!(
        companion_tauri::setup::settings::pane("https://example.org").is_none(),
        "the setup route does not open a web address"
    );
}

/// KR-REQ-13.08: the desktop and mobile applications build on the one native client library.
/// `kr-client` is a dependency of this crate for every platform, and the desktop platforms add a
/// feature to that same library rather than naming a client of their own.
#[test]
fn every_platform_builds_on_the_one_native_client_library() {
    let manifest = std::fs::read_to_string(crate_root().join("Cargo.toml"))
        .expect("the crate's manifest can be read");
    let mut section = String::new();
    let mut everywhere = false;
    let mut per_platform = Vec::new();
    for line in manifest.lines() {
        let line = line.trim_end();
        if let Some(name) = line
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
        {
            section = name.to_owned();
            continue;
        }
        if !line.starts_with("kr-client") {
            continue;
        }
        if section == "dependencies" {
            everywhere = true;
        } else if section.ends_with(".dependencies") && section.starts_with("target.") {
            per_platform.push((section.clone(), line.to_owned()));
        }
    }
    assert!(
        everywhere,
        "kr-client is a dependency of every platform's build"
    );
    for (section, line) in &per_platform {
        assert!(
            line.starts_with("kr-client = { workspace = true, features"),
            "{section} adds features to the same library rather than another client: {line}"
        );
    }
    assert!(
        !manifest.contains("kr-client-mobile") && !manifest.contains("kr-client-desktop"),
        "no platform has a client of its own"
    );
}

/// The application identifier on every platform is the one the website's association documents
/// and the push service's registered apps name, so the phone's sign-in can come back to it.
///
/// Apple honours an HTTPS callback only for the bundle the domain's association names, and Android
/// hands a verified link only to the package the domain's asset links name; both name
/// `to.kala.reach`. The keychain groups and the extension's identifier follow from it.
#[test]
fn the_application_identifier_is_the_one_the_website_associates_on_every_platform() {
    const IDENTIFIER: &str = "to.kala.reach";
    let root = crate_root();
    let text = |relative: &str| {
        std::fs::read_to_string(root.join(relative))
            .unwrap_or_else(|error| panic!("{relative} could not be read: {error}"))
    };
    assert_eq!(configuration()["identifier"], serde_json::json!(IDENTIFIER));

    let project = text("gen/apple/project.yml");
    for expected in [
        "  bundleIdPrefix: to.kala.reach\n",
        "      PRODUCT_BUNDLE_IDENTIFIER: to.kala.reach\n",
        "        PRODUCT_BUNDLE_IDENTIFIER: to.kala.reach.notifications\n",
        "        PRODUCT_BUNDLE_IDENTIFIER: to.kala.reach.native-tests\n",
        "        PRODUCT_BUNDLE_IDENTIFIER: to.kala.reach.uitests\n",
        "        KRPrivateKeychainGroup: $(AppIdentifierPrefix)to.kala.reach\n",
        "        KRSharedKeychainGroup: $(AppIdentifierPrefix)to.kala.reach.shared\n",
    ] {
        assert!(project.contains(expected), "project.yml lacks {expected:?}");
    }
    // One Apple team for every target: the prefix of each keychain group and of the application
    // identifier the website's association names. The project chooses no certificate and no
    // provisioning profile; whoever signs does.
    assert_eq!(
        project.matches("DEVELOPMENT_TEAM:").count(),
        1,
        "project.yml names the team once, for every target"
    );
    assert!(
        project.contains("\nsettings:\n  base:\n    DEVELOPMENT_TEAM: L775WGST9V\n"),
        "the project names the organisation's Apple team"
    );
    // What signs a build is the signer's: the project reads each choice from a build setting that
    // is undefined unless whoever builds defines it, and names no identity, profile or style of its
    // own, so a simulator build and an unsigned build are what they were.
    for line in project.lines() {
        for chosen_by_the_signer in [
            "CODE_SIGN_IDENTITY",
            "PROVISIONING_PROFILE",
            "CODE_SIGN_STYLE",
            "OTHER_CODE_SIGN_FLAGS",
        ] {
            if line.contains(chosen_by_the_signer) {
                assert!(
                    line.contains("$(KR_"),
                    "project.yml names {chosen_by_the_signer} without reading it from a build \
                     setting of the signer's: {line}"
                );
            }
        }
    }
    for read_from_the_signer in [
        "KR_SIGN_STYLE",
        "KR_SIGN_IDENTITY",
        "KR_SIGN_FLAGS",
        "KR_APP_PROFILE",
        "KR_EXTENSION_PROFILE",
        "KR_RUNNER_PROFILE",
    ] {
        assert!(
            project.contains(&format!("$({read_from_the_signer}")),
            "project.yml does not read {read_from_the_signer}"
        );
    }
    // The generated project carries those references and no value of its own.
    let generated = text("gen/apple/companion-tauri.xcodeproj/project.pbxproj");
    for line in generated
        .lines()
        .filter(|line| line.contains("PROVISIONING_PROFILE_SPECIFIER"))
    {
        assert!(
            line.contains("$(KR_"),
            "the generated project names a provisioning profile of its own: {line}"
        );
    }
    // The application's own group first: the platform files an item written without a group
    // under the first one, and the extension may read the shared one.
    let application = project
        .split("  companion-tauri_iOS:\n")
        .nth(1)
        .expect("project.yml describes the application target");
    let groups = application
        .split("keychain-access-groups:\n")
        .nth(1)
        .expect("the application declares its keychain groups");
    let listed: Vec<&str> = groups.lines().take(2).map(str::trim).collect();
    assert_eq!(
        listed,
        [
            "- $(AppIdentifierPrefix)to.kala.reach",
            "- $(AppIdentifierPrefix)to.kala.reach.shared"
        ]
    );

    // The sign-in's HTTPS callback and the credentials association belong to this application
    // alone: the extension needs neither, and the website's association names the application.
    let entitlements = text("gen/apple/companion-tauri_iOS/companion-tauri_iOS.entitlements");
    for domain in ["applinks:reach.kala.to", "webcredentials:reach.kala.to"] {
        assert!(
            project.contains(&format!("          - {domain}\n")),
            "project.yml lacks the associated domain {domain}"
        );
        assert!(
            entitlements.contains(&format!("<string>{domain}</string>")),
            "the application's entitlements lack the associated domain {domain}"
        );
    }
    assert!(
        !text("gen/apple/KalaReachNotificationService/KalaReachNotificationService.entitlements")
            .contains("associated-domains"),
        "the extension declares no associated domain"
    );

    // What the project generator wrote from it agrees.
    let pbxproj = text("gen/apple/companion-tauri.xcodeproj/project.pbxproj");
    let identifiers: Vec<String> = pbxproj
        .lines()
        .filter_map(|line| line.trim().strip_prefix("PRODUCT_BUNDLE_IDENTIFIER = "))
        .map(|value| value.trim_end_matches(';').trim_matches('"').to_owned())
        .collect();
    assert_eq!(identifiers.len(), 8, "{identifiers:?}");
    for identifier in &identifiers {
        assert!(
            [
                "to.kala.reach",
                "to.kala.reach.notifications",
                "to.kala.reach.native-tests",
                "to.kala.reach.uitests"
            ]
            .contains(&identifier.as_str()),
            "the generated project names {identifier}"
        );
    }
    // The team reaches the project Xcode reads: every value in it is the one team, and none is
    // narrowed to a single SDK, which would leave a build for another SDK under a different team.
    assert!(
        !pbxproj.contains("DEVELOPMENT_TEAM["),
        "the generated project narrows its team to one SDK"
    );
    let teams: Vec<&str> = pbxproj
        .lines()
        .filter_map(|line| line.trim().strip_prefix("DEVELOPMENT_TEAM = "))
        .collect();
    assert!(!teams.is_empty(), "the generated project names no team");
    for team in teams {
        assert_eq!(
            team, "L775WGST9V;",
            "the generated project names another team"
        );
    }
    for generated in [
        "gen/apple/companion-tauri_iOS/Info.plist",
        "gen/apple/companion-tauri_iOS/companion-tauri_iOS.entitlements",
        "gen/apple/KalaReachNotificationService/Info.plist",
        "gen/apple/KalaReachNotificationService/KalaReachNotificationService.entitlements",
    ] {
        let content = text(generated);
        assert!(
            content.contains("$(AppIdentifierPrefix)to.kala.reach.shared</string>"),
            "{generated} names the shared group"
        );
        assert!(
            !content.contains("to.kala.reach.companion"),
            "{generated} still names the old identifier"
        );
    }

    let gradle = text("gen/android/app/build.gradle.kts");
    assert!(gradle.contains("    namespace = \"to.kala.reach\"\n"));
    assert!(gradle.contains("        applicationId = \"to.kala.reach\"\n"));
    // The activity sits in the package the generated activity classes and the native entry
    // points are derived into, which is the identifier itself.
    assert!(
        text("gen/android/app/src/main/java/to/kala/reach/MainActivity.kt")
            .starts_with("package to.kala.reach\n")
    );
    assert!(
        !root
            .join("gen/android/app/src/main/java/to/kala/reach/companion/MainActivity.kt")
            .exists()
    );
}

/// Push on iOS is wired the way the project's owner decided, and a build that cannot reach Firebase
/// still launches.
///
/// Firebase's own hook into the application delegate is off, because the delegate belongs to the
/// windowing library and the hook would wrap methods of it that have nothing to do with push;
/// registration tokens are not made until the person agrees to notifications; only the messaging
/// library is linked, so no analytics installation is written; the library is pinned by revision,
/// and the application's deployment target is the one the library and the bundle configuration
/// name. The configuration file is the build owner's, never the repository's.
#[test]
fn push_on_ios_is_wired_without_borrowing_the_delegate_or_the_account_configuration() {
    let root = crate_root();
    let text = |relative: &str| {
        std::fs::read_to_string(root.join(relative))
            .unwrap_or_else(|error| panic!("{relative} could not be read: {error}"))
    };
    let project = text("gen/apple/project.yml");
    for expected in [
        "        FirebaseAppDelegateProxyEnabled: false\n",
        "        FirebaseMessagingAutoInitEnabled: false\n",
        "      - package: Firebase\n        product: FirebaseMessaging\n",
        "    iOS: 17.0\n",
    ] {
        assert!(project.contains(expected), "project.yml lacks {expected:?}");
    }
    assert!(
        !project.contains("FirebaseAnalytics") && !project.contains("product: FirebaseCore"),
        "only the messaging library is linked"
    );
    let revision = project
        .split("  Firebase:\n")
        .nth(1)
        .and_then(|section| {
            section
                .lines()
                .find_map(|line| line.trim().strip_prefix("revision: "))
        })
        .expect("the Firebase package is pinned by revision");
    assert!(
        revision.len() == 40 && revision.chars().all(|each| each.is_ascii_hexdigit()),
        "the Firebase revision is a full commit: {revision}"
    );
    assert_eq!(
        configuration()["bundle"]["iOS"]["minimumSystemVersion"],
        serde_json::json!("17.0"),
        "the bundle and the project agree on the deployment target"
    );

    // The launch code is the application's alone: the native tests build the decisions without the
    // Firebase library and without a launch.
    let target = |name: &str| {
        let after = project
            .split(&format!("  {name}:\n"))
            .nth(1)
            .unwrap_or_else(|| panic!("project.yml describes {name}"));
        // The target ends at the next line indented by exactly one level.
        let mut block = String::new();
        for line in after.lines() {
            let one_level = line.starts_with("  ") && !line.starts_with("   ");
            if one_level && !line.trim().is_empty() && !line.trim_start().starts_with('#') {
                break;
            }
            block.push_str(line);
            block.push('\n');
        }
        block
    };
    assert!(
        project.contains("native/ios/KalaReachApp"),
        "the application compiles the launch code"
    );
    for other in ["KalaReachNativeTests", "KalaReachNotificationService"] {
        assert!(
            !target(other).contains("KalaReachApp"),
            "{other} must not compile the application's launch code"
        );
    }

    // The configuration is the account's, so the repository holds none and ignores the local file
    // that names where it is.
    let ignored = text("gen/apple/.gitignore");
    assert!(
        ignored.lines().any(|line| line == "Local.xcconfig"),
        "the machine-local build settings are ignored"
    );
    let tracked = String::from_utf8(
        std::process::Command::new("git")
            .args(["ls-files", "--", "."])
            .current_dir(&root)
            .output()
            .expect("git runs")
            .stdout,
    )
    .expect("git lists paths as text");
    assert!(
        !tracked
            .lines()
            .any(|line| line.ends_with("GoogleService-Info.plist")
                || line.ends_with("Local.xcconfig")),
        "the repository holds an account's Firebase configuration or a machine's settings"
    );
}

/// The application's launch never asks the person for notifications, and it keeps its delegate.
///
/// The launch reads where the permission stands and registers for a token, which shows nothing; the
/// ask belongs where the person can see why, so no file of the launch path names the call that
/// shows the prompt or the push registration's own start, which makes it. And the delegate that is
/// set to nil and back to reset the system's cache of the methods it answers is held first: its
/// property does not keep it alive, and nothing else of the application does.
#[test]
fn the_launch_never_asks_for_notifications_and_keeps_its_delegate() {
    let root = crate_root();
    let native = root.join("../native/ios");
    let text = |relative: &str| {
        std::fs::read_to_string(native.join(relative))
            .unwrap_or_else(|error| panic!("{relative} could not be read: {error}"))
    };
    for file in [
        "KalaReachApp/KRNativeLaunch.swift",
        "KalaReachApp/PushStartup.swift",
        "KalaReachApp/LaunchHook.m",
        "KalaReachNative/LaunchPlan.swift",
        "KalaReachNative/DelegateMethods.swift",
    ] {
        let source = text(file);
        for asking in [
            "requestAuthorization",
            "PushRegistration.shared.start(",
            "registration.start(",
        ] {
            assert!(
                !source.contains(asking),
                "{file} asks for notifications with {asking}"
            );
        }
    }

    let startup = text("KalaReachApp/PushStartup.swift");
    assert!(
        startup.contains("private static var heldDelegate: UIApplicationDelegate?"),
        "the delegate is held in a stored property of the type"
    );
    let held = startup
        .find("heldDelegate = delegate")
        .expect("the delegate is held");
    let reset = startup
        .find("UIApplication.shared.delegate = nil")
        .expect("the delegate is reset");
    assert!(held < reset, "the delegate is held before it is reset");
    assert_eq!(
        startup
            .matches("UIApplication.shared.delegate = delegate")
            .count(),
        1,
        "the delegate is set back once"
    );
}

/// Every file of the application that the repository holds, as a path relative to it.
///
/// What a build leaves beside them (generated projects, caches, symbolic links to libraries) is
/// not what ships, and reading it would make this test depend on what happened to be built here. A
/// file that is new and not yet staged is listed as well, so a local run reads what a commit will.
fn repository_files(application: &Path) -> Vec<String> {
    let listed = std::process::Command::new("git")
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .current_dir(application)
        .output()
        .expect("git can list the application's files");
    assert!(
        listed.status.success(),
        "git could not list the application's files: {}",
        String::from_utf8_lossy(&listed.stderr)
    );
    let mut names: Vec<String> = listed
        .stdout
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
        .map(|name| String::from_utf8(name.to_vec()).expect("a file has a UTF-8 name"))
        .collect();
    names.sort();
    names.dedup();
    names
}

/// The dotted name a line holds at `at`, up to the first character a name cannot hold.
fn dotted_name_at(line: &str, at: usize) -> &str {
    let rest = &line[at..];
    let end = rest
        .find(|character: char| !(character.is_alphanumeric() || "_.$".contains(character)))
        .unwrap_or(rest.len());
    &rest[..end]
}

/// Whether a dotted name under the namespace is a class: package names in lower case, if any, and
/// then a class name that starts with a capital and has a lower-case letter in it, which is what
/// tells `PreviewWorker` from a constant such as `START`. With `or_package`, a trailing dot makes
/// it the prefix of a package. `to.kala.reach.companion.fileprovider` and
/// `to.kala.reach.companion.permission.READ` are names a build would file state under, not classes.
fn names_a_class(name: &str, namespace: &str, or_package: bool) -> bool {
    let Some(rest) = name
        .strip_prefix(namespace)
        .and_then(|rest| rest.strip_prefix('.'))
    else {
        return false;
    };
    let mut segments: Vec<&str> = rest.split('.').collect();
    let last = segments.pop().unwrap_or("");
    let package = |segment: &str| segment.chars().next().is_some_and(char::is_lowercase);
    let class =
        last.chars().next().is_some_and(char::is_uppercase) && last.chars().any(char::is_lowercase);
    segments.iter().all(|segment| package(segment))
        && (class || (or_package && last.is_empty() && !segments.is_empty()))
}

const KEPT_NAMESPACE: &str = "to.kala.reach.companion";
const MANIFEST: &str = "src-tauri/gen/android/app/src/main/AndroidManifest.xml";
/// The packaging check's scripts, which name the classes the packaged application must carry.
const NAMES_CLASSES: [&str; 2] = [
    "scripts/android-classes.mjs",
    "scripts/android-classes-selftest.mjs",
];

/// Whether a line of `file` may hold the Kotlin and Java namespace the application keeps: where it
/// names a package or a class, which is a `package` or `import` line, the manifest's component
/// classes, and the class and package names the packaging check lists. A name under the namespace
/// anywhere else, a notification channel or an authority or a permission or a store, is a name that
/// should have followed the application identifier.
fn may_hold_the_namespace(file: &str, line: &str) -> bool {
    let trimmed = line.trim_start();
    if trimmed.starts_with(&format!("package {KEPT_NAMESPACE}"))
        || trimmed.starts_with(&format!("import {KEPT_NAMESPACE}"))
    {
        return true;
    }
    line.match_indices(KEPT_NAMESPACE).all(|(at, _)| {
        let name = dotted_name_at(line, at);
        if file == MANIFEST {
            // A component's name, on a line that holds nothing else.
            let alone = trimmed
                .strip_prefix("android:name=\"")
                .and_then(|rest| rest.strip_suffix('"'));
            alone == Some(name) && names_a_class(name, KEPT_NAMESPACE, false)
        } else {
            NAMES_CLASSES.contains(&file) && names_a_class(name, KEPT_NAMESPACE, true)
        }
    })
}

#[test]
fn the_namespace_is_held_only_where_it_names_a_class_or_a_package() {
    let component =
        "            android:name=\"to.kala.reach.companion.push.KalaReachMessagingService\"";
    assert!(may_hold_the_namespace(MANIFEST, component));
    assert!(may_hold_the_namespace(
        MANIFEST,
        "            android:name=\"to.kala.reach.companion.Bridge\""
    ));
    // A permission, an authority, a store and a channel are filed under the identifier.
    for refused in [
        "android:name=\"to.kala.reach.companion.permission.READ\"",
        "android:authorities=\"to.kala.reach.companion.push.Share\"",
        "android:authorities=\"to.kala.reach.companion.fileprovider\"",
        "<meta-data android:value=\"to.kala.reach.companion.push.Alerts\" />",
        "android:name=\"to.kala.reach.companion.voice.START\"",
        "android:name=\"to.kala.reach.companion.Bridge\" android:authorities=\"to.kala.reach.companion.push.Share\"",
    ] {
        assert!(!may_hold_the_namespace(MANIFEST, refused), "{refused}");
    }
    let script = "  'to.kala.reach.companion.push.PreviewWorker'";
    assert!(may_hold_the_namespace(
        "scripts/android-classes.mjs",
        script
    ));
    assert!(may_hold_the_namespace(
        "scripts/android-classes.mjs",
        "const HAND_WRITTEN = ['to.kala.reach.companion.push.', 'to.kala.reach.companion.mobile.']"
    ));
    assert!(!may_hold_the_namespace(
        "scripts/android-classes.mjs",
        "'to.kala.reach.companion.push'"
    ));
    // Anywhere else only a package or an import line holds it.
    assert!(!may_hold_the_namespace(
        "native/x/Alerts.kt",
        "const val X = \"to.kala.reach.companion.push\""
    ));
    assert!(may_hold_the_namespace(
        "native/x/Alerts.kt",
        "import to.kala.reach.companion.mobile.Sealer"
    ));
    assert!(!names_a_class(
        "to.kala.reach.companion",
        KEPT_NAMESPACE,
        true
    ));
    assert!(names_a_class(
        "to.kala.reach.companion.push.",
        KEPT_NAMESPACE,
        true
    ));
    assert!(!names_a_class(
        "to.kala.reach.companion.push.",
        KEPT_NAMESPACE,
        false
    ));
}

/// The names an earlier identifier and an earlier Apple team gave the application are gone.
///
/// The Kotlin and Java package `to.kala.reach.companion` stays, and `may_hold_the_namespace` says
/// where it may appear.
#[test]
fn no_file_names_an_identifier_or_a_team_the_application_no_longer_has() {
    // These name the retired spellings in order to refuse them.
    const REFUSES_THEM: [&str; 3] = [
        "src-tauri/tests/boundary.rs",
        "scripts/identifiers.mjs",
        "scripts/identifiers-selftest.mjs",
    ];
    let application = crate_root()
        .parent()
        .expect("the crate sits inside the application's directory")
        .to_owned();
    let files = repository_files(&application);
    assert!(
        files.len() > 100,
        "the application's files were listed: {}",
        files.len()
    );
    let mut stale = Vec::new();
    for relative in files {
        if REFUSES_THEM.contains(&relative.as_str()) {
            continue;
        }
        let path = application.join(&relative);
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            // Listed and deleted, and the deletion not yet staged.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => panic!("{} could not be read: {error}", path.display()),
        };
        // A file that is not text (an image, a font) names no identifier a person wrote.
        let Ok(text) = String::from_utf8(bytes) else {
            continue;
        };
        for (number, line) in text.lines().enumerate() {
            let retired = line.contains("to.kala.companion") || line.contains("JT6GW3W9W6");
            let misplaced =
                line.contains(KEPT_NAMESPACE) && !may_hold_the_namespace(&relative, line);
            if retired || misplaced {
                stale.push(format!("{relative}:{}: {}", number + 1, line.trim()));
            }
        }
    }
    assert!(
        stale.is_empty(),
        "these lines name an identifier or a team the application no longer has:\n{}",
        stale.join("\n")
    );
}

/* ---- The declared platform floors ------------------------------------------------------------
 *
 * Each release build's declared minimum is section 3's baseline: iOS and iPadOS 17, Android 10
 * (API level 29) and macOS 14. A floor is declared in several places that nothing makes agree: the
 * Tauri configuration, the generated Apple project and its Podfile, the Swift packages the plugin
 * is built from, and the Gradle files of the application and of the plugin. A build takes the
 * highest of them where it takes any one, so a place left at an older release is a floor the
 * application would declare to a store and not keep. These tests read every file the application
 * holds that declares one, found by what it is, and hold each declaration to the baseline.
 */

/// The platforms a floor is declared for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Floor {
    Ios,
    Macos,
    Android,
}

impl Floor {
    fn name(self) -> &'static str {
        match self {
            Floor::Ios => "iOS",
            Floor::Macos => "macOS",
            Floor::Android => "Android",
        }
    }

    /// The oldest release the platform supports, which a declaration names whole.
    fn baseline(self) -> Version {
        match self {
            Floor::Ios => (17, 0, 0),
            Floor::Macos => (14, 0, 0),
            Floor::Android => (29, 0, 0),
        }
    }
}

/// A version as a declaration writes it: major, minor and patch, the last two 0 where it gives none.
type Version = (u32, u32, u32);

/// One floor, as a file declares it.
#[derive(Debug)]
struct Declared {
    file: String,
    line: usize,
    platform: Floor,
    version: Version,
    text: String,
}

/// The version a declaration writes: `17.0`, `'14.0'`, `29`, `17.0.1`, `.v17` or `.v10_13`. Text that
/// is none of these has no version, and a floor that names one nothing can read is a failure.
fn version_in(text: &str) -> Option<Version> {
    let quoted = text.trim().trim_matches(|c: char| c == '"' || c == '\'');
    // Swift's own spelling, `.v14` or `.v10_13`, or `IOSVersion.v14`.
    let digits = match quoted.rfind(".v") {
        Some(at) => &quoted[at + 2..],
        None => quoted,
    };
    let mut parts = digits.split(['.', '_']);
    let mut next = |required: bool| -> Option<u32> {
        match parts.next() {
            Some(part) => part.parse().ok(),
            None if required => None,
            None => Some(0),
        }
    };
    let version = (next(true)?, next(false)?, next(false)?);
    // Nothing may follow the third number.
    parts.next().is_none().then_some(version)
}

/// What follows `marker` on a line, up to `end`.
fn between<'a>(line: &'a str, marker: &str, end: char) -> Option<&'a str> {
    let rest = &line[line.find(marker)? + marker.len()..];
    Some(&rest[..rest.find(end)?])
}

/// The value written after `name` on a line, as `name = value;`, `name value` or `name: value`,
/// with a line comment, a semicolon and a comma taken off. `name` must stand alone as a word.
fn value_after<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let mut from = 0;
    while let Some(found) = line[from..].find(name) {
        let start = from + found;
        let end = start + name.len();
        let before_ok = line[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !(c.is_alphanumeric() || c == '_'));
        let after = &line[end..];
        let after_ok = after
            .chars()
            .next()
            .is_none_or(|c| !(c.is_alphanumeric() || c == '_'));
        if before_ok && after_ok {
            let rest = after.trim_start().trim_start_matches(['=', ':']).trim();
            let rest = rest.split("//").next().unwrap_or(rest);
            // A YAML comment, which the line may end in.
            let rest = rest.split(" #").next().unwrap_or(rest);
            return Some(rest.trim().trim_end_matches([';', ',']).trim());
        }
        from = end;
    }
    None
}

/// Every floor a file declares, as its line, its platform and the text that names the version. A
/// file is read by what it is: a floor that is declared and cannot be read stops the test.
fn floors_in(name: &str, text: &str) -> Vec<(usize, Floor, String)> {
    let mut found = Vec::new();
    let mut in_deployment_target: Option<usize> = None;
    for (index, line) in text.lines().enumerate() {
        let number = index + 1;
        let trimmed = line.trim();
        // A comment line says nothing a floor is read from, whatever words it holds.
        if name == "project.yml" && trimmed.starts_with('#') {
            continue;
        }
        if name == "build.gradle" || name == "build.gradle.kts" {
            for key in ["minSdk", "minSdkVersion"] {
                if let Some(value) = value_after(trimmed, key) {
                    found.push((number, Floor::Android, value.to_owned()));
                }
            }
        }
        if name == "Package.swift" {
            for (marker, platform) in [(".iOS(", Floor::Ios), (".macOS(", Floor::Macos)] {
                if let Some(inside) = between(trimmed, marker, ')') {
                    found.push((number, platform, inside.to_owned()));
                }
            }
        }
        if name == "project.yml" {
            let indent = line.len() - line.trim_start().len();
            if let Some(rest) = trimmed.strip_prefix("deploymentTarget:") {
                // A scalar on the same line is a form this scan does not read, and it is refused
                // rather than passed over.
                assert!(
                    rest.trim().is_empty() || rest.trim().starts_with('#'),
                    "{name}:{number}: a deployment target written on one line, which the scan does not read"
                );
                in_deployment_target = Some(indent);
                continue;
            }
            if let Some(opened_at) = in_deployment_target {
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    continue;
                }
                if indent <= opened_at {
                    in_deployment_target = None;
                } else if let Some((key, value)) = trimmed.split_once(':') {
                    let platform = match key.trim() {
                        "iOS" => Floor::Ios,
                        "macOS" => Floor::Macos,
                        other => panic!("{name}:{number}: a deployment target for {other}"),
                    };
                    // The value ends where a comment on its line begins.
                    let value = value.split(" #").next().unwrap_or(value);
                    found.push((number, platform, value.to_owned()));
                }
            }
        }
        // A floor written as a build setting, which in the project description overrides the
        // deployment target above, and which the generated project carries as it is.
        if name == "project.pbxproj" || name == "project.yml" {
            for (setting, platform) in [
                ("IPHONEOS_DEPLOYMENT_TARGET", Floor::Ios),
                ("MACOSX_DEPLOYMENT_TARGET", Floor::Macos),
            ] {
                if let Some(value) = value_after(trimmed, setting) {
                    found.push((number, platform, value.to_owned()));
                }
            }
        }
        if name == "Podfile"
            && let Some(rest) = trimmed.strip_prefix("platform")
        {
            let rest = rest.trim_start();
            for (marker, platform) in [(":ios", Floor::Ios), (":osx", Floor::Macos)] {
                if let Some(value) = rest.strip_prefix(marker) {
                    let value = value.trim_start().trim_start_matches(',').trim();
                    found.push((number, platform, value.to_owned()));
                }
            }
        }
    }
    if name.ends_with(".plist") {
        // A key and its value may be on one line or on two, so the text is read as a whole.
        for (key, platform) in [
            ("MinimumOSVersion", Floor::Ios),
            ("LSMinimumSystemVersion", Floor::Macos),
        ] {
            let marker = format!("<key>{key}</key>");
            let mut from = 0;
            while let Some(found_at) = text[from..].find(&marker) {
                let after = from + found_at + marker.len();
                let value = between(&text[after..], "<string>", '<')
                    .unwrap_or_else(|| panic!("{name}: {key} has no string value"));
                let line = text[..from + found_at].matches('\n').count() + 1;
                found.push((line, platform, value.to_owned()));
                from = after;
            }
        }
    }
    found
}

/// A floor as a file declares it. A declaration with no version a reader can find in it stops the
/// test, so a floor written a way this scan does not read is never one it passes over.
fn declared(file: &str, line: usize, platform: Floor, text: &str) -> Declared {
    let version =
        version_in(text).unwrap_or_else(|| panic!("{file}:{line}: no version in {text:?}"));
    Declared {
        file: file.to_owned(),
        line,
        platform,
        version,
        text: text.trim().to_owned(),
    }
}

/// Every floor the application's files declare.
fn declared_floors() -> Vec<Declared> {
    let application = crate_root()
        .parent()
        .expect("the crate sits in the application")
        .to_path_buf();
    let mut found = Vec::new();
    for file in repository_files(&application) {
        let name = file.rsplit('/').next().unwrap_or(&file);
        let path = application.join(&file);
        if file == "src-tauri/tauri.conf.json" {
            let bundle = read(&path)["bundle"].clone();
            for (key, platform, field) in [
                ("macOS", Floor::Macos, "minimumSystemVersion"),
                ("iOS", Floor::Ios, "minimumSystemVersion"),
                ("android", Floor::Android, "minSdkVersion"),
            ] {
                let value = &bundle[key][field];
                let text = value
                    .as_str()
                    .map_or_else(|| value.to_string(), std::borrow::ToOwned::to_owned);
                found.push(declared(&file, 0, platform, &text));
            }
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        for (line, platform, value) in floors_in(name, &text) {
            found.push(declared(&file, line, platform, &value));
        }
    }
    found
}

/// KR-REQ-03.05: every floor declared for `platform` is the baseline.
fn assert_every_floor_is_the_baseline(platform: Floor) {
    let off: Vec<String> = declared_floors()
        .into_iter()
        .filter(|declared| declared.platform == platform && declared.version != platform.baseline())
        .map(|declared| format!("{}:{}: {}", declared.file, declared.line, declared.text))
        .collect();
    assert!(
        off.is_empty(),
        "these declare a {} floor other than section 3's baseline {:?}:\n{}",
        platform.name(),
        platform.baseline(),
        off.join("\n")
    );
}

#[test]
fn every_ios_floor_the_application_declares_is_ios_17() {
    assert_every_floor_is_the_baseline(Floor::Ios);
}

#[test]
fn every_android_floor_the_application_declares_is_api_29() {
    assert_every_floor_is_the_baseline(Floor::Android);
}

#[test]
fn every_macos_floor_the_application_declares_is_macos_14() {
    assert_every_floor_is_the_baseline(Floor::Macos);
}

/// The scan above finds a floor by the kind of file that declares it, so a file that moved or was
/// renamed would leave it passing over nothing. These are the places the application declares a
/// floor now; one that is gone fails here, and one that is new is held to the baseline above.
#[test]
fn the_floors_are_declared_where_the_scan_looks() {
    let declared = declared_floors();
    for (file, platform) in [
        ("src-tauri/tauri.conf.json", Floor::Macos),
        ("src-tauri/tauri.conf.json", Floor::Ios),
        ("src-tauri/tauri.conf.json", Floor::Android),
        ("src-tauri/gen/apple/project.yml", Floor::Ios),
        (
            "src-tauri/gen/apple/companion-tauri.xcodeproj/project.pbxproj",
            Floor::Ios,
        ),
        ("src-tauri/gen/apple/Podfile", Floor::Ios),
        ("src-tauri/gen/apple/Podfile", Floor::Macos),
        ("native/platform/ios/Package.swift", Floor::Ios),
        ("native/platform/ios/Package.swift", Floor::Macos),
        ("native/platform/ios/Session/Package.swift", Floor::Ios),
        ("native/platform/ios/Session/Package.swift", Floor::Macos),
        ("src-tauri/gen/android/app/build.gradle.kts", Floor::Android),
        ("native/platform/android/build.gradle.kts", Floor::Android),
    ] {
        assert!(
            declared
                .iter()
                .any(|found| found.file == file && found.platform == platform),
            "{file} declares no {platform:?} floor, or is not where the scan looks"
        );
    }
}

/// KR-REQ-13.19: a change of the system's font scale reaches the page while the application is
/// open, and it does so because the system restarts the activity, which reloads the page at the new
/// size. An activity that declares it handles the change itself is not restarted, and its web view
/// keeps the size the page loaded with, so the person's new text size would not arrive until the
/// application was closed and opened again.
#[test]
fn the_android_activity_is_restarted_by_a_font_scale_change_so_the_page_follows_it() {
    let manifest =
        std::fs::read_to_string(crate_root().join("gen/android/app/src/main/AndroidManifest.xml"))
            .expect("the application's manifest can be read");
    // The main activity's own element, whatever order the manifest lists its activities in.
    let activity = manifest
        .split("<activity")
        .find(|element| element.contains("android:name=\".MainActivity\""))
        .expect("the manifest declares the main activity");
    let changes = activity
        .split("android:configChanges=\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("the main activity declares the configuration changes it handles");
    let handled: Vec<&str> = changes.split('|').collect();
    assert!(
        !handled.contains(&"fontScale"),
        "the main activity handles a change of fontScale itself, so its web view keeps the old text size: {changes}"
    );
    // What it does handle, so a change of one of these is not a restart that loses the person's place.
    for needed in ["uiMode", "screenSize", "orientation"] {
        assert!(
            handled.contains(&needed),
            "the main activity does not handle {needed}: {changes}"
        );
    }
}

/// An XML document's text with its comments taken out, so a name in a comment that explains an
/// entry is not read as the entry.
///
/// A comment ends at the first `-->` that comes after its opening `<!--`, so `<!-->` and `<!--->`
/// are openings that run on to the next end and not comments that close at once.
fn without_comments(document: &str) -> String {
    let mut declared = String::new();
    let mut rest = document;
    while let Some(start) = rest.find("<!--") {
        declared.push_str(&rest[..start]);
        let inside = start + "<!--".len();
        let end = rest[inside..]
            .find("-->")
            .expect("every comment in the document is closed");
        rest = &rest[inside + end + "-->".len()..];
    }
    declared.push_str(rest);
    declared
}

/// Where the Android application's manifest and resources are.
fn android_main() -> PathBuf {
    crate_root().join("gen/android/app/src/main")
}

/// The opening tag of the manifest's `<application>` element, with its attributes.
fn android_application() -> String {
    let manifest = without_comments(
        &std::fs::read_to_string(android_main().join("AndroidManifest.xml"))
            .expect("the application's manifest can be read"),
    );
    manifest
        .split("<application")
        .nth(1)
        .and_then(|rest| rest.split('>').next())
        .expect("the manifest declares the application")
        .to_owned()
}

/// The value of one attribute of an element's text, whatever order its attributes come in. The
/// name must follow white space, and the value runs to the next double quote with nothing taken
/// off it, so `domain="root "` is not `root`: the platform skips a rule written that way, and
/// every comparison here is exact for the same reason.
fn attribute<'a>(element: &'a str, name: &str) -> Option<&'a str> {
    let prefix = format!("{name}=\"");
    element
        .match_indices(prefix.as_str())
        .find(|(start, _)| element[..*start].ends_with(char::is_whitespace))
        .and_then(|(start, _)| element[start + prefix.len()..].split('"').next())
}

/// What an `<exclude>` tag holds, after its name, besides a `domain` and a `path` attribute with a
/// double-quoted value each: another attribute, such as `requireFlags`, which makes a rule
/// conditional, or text that is no attribute.
fn foreign_parts(rest: &str) -> Vec<&str> {
    let mut parts: Vec<&str> = rest.split('"').step_by(2).map(str::trim).collect();
    // What follows the last closing quote is nothing, or the `/` that ends an empty element.
    let last = parts.pop().unwrap_or_default();
    parts.retain(|part| !matches!(*part, "domain=" | "path="));
    if !matches!(last, "" | "/") {
        parts.push(last);
    }
    parts
}

/// The forms in a rules file that the cases' text reading could take for something else: a CDATA
/// section, a declaration or a processing instruction holds text that is no element, a single
/// quote or white space around an `=` writes an attribute that the reading does not find, an
/// element whose name only begins as `<exclude` is no exclude, and an exclude with an attribute
/// besides `domain` and `path` can be conditional. The files are ours, so a form out of the
/// ordinary is a fault of the file and not a form to read.
fn unread_forms(document: &str) -> Vec<String> {
    let mut found = Vec::new();
    // The document is read with its comments taken out, so a `<!` here is no comment: a CDATA
    // section or a declaration, each of which holds text that is no element.
    for (at, _) in document.match_indices("<!") {
        found.push(if document[at..].starts_with("<![CDATA[") {
            "a CDATA section".to_owned()
        } else {
            "a declaration that is no comment".to_owned()
        });
    }
    // The file's own declaration at its start is the one `<?` it may hold: a processing instruction
    // after it holds text that is no element.
    let after_declaration = document
        .strip_prefix("<?xml")
        .filter(|rest| rest.starts_with(char::is_whitespace))
        .and_then(|rest| rest.split_once("?>"))
        .map_or(document, |(_, rest)| rest);
    if after_declaration.contains("<?") {
        found.push("a processing instruction after the file's declaration".to_owned());
    }
    for tag in document
        .split('<')
        .skip(1)
        .map(|tag| tag.split('>').next().unwrap_or_default())
    {
        if tag.contains('\'') {
            found.push(format!("a single quote in <{tag}>"));
        }
        let letters: Vec<char> = tag.chars().collect();
        let spaced = letters.iter().enumerate().any(|(at, letter)| {
            *letter == '='
                && ((at > 0 && letters[at - 1].is_whitespace())
                    || letters.get(at + 1).is_some_and(|next| next.is_whitespace()))
        });
        if spaced {
            found.push(format!("white space around an = in <{tag}>"));
        }
        if let Some(rest) = tag.strip_prefix("exclude") {
            if rest.starts_with(char::is_whitespace) {
                for part in foreign_parts(rest) {
                    found.push(format!(
                        "{part:?} in <{tag}>, where an exclude holds a domain and a path only"
                    ));
                }
            } else {
                found.push(format!(
                    "an element that begins as <exclude> and has another name, <{tag}>"
                ));
            }
        }
    }
    found
}

/// The rules file that an attribute of the application names, read from the resources it points
/// at, with its comments taken out.
fn android_rules(attribute_name: &str) -> String {
    let application = android_application();
    let name = attribute(&application, &format!("android:{attribute_name}"))
        .and_then(|value| value.strip_prefix("@xml/"))
        .unwrap_or_else(|| panic!("the application declares no android:{attribute_name}"));
    let file = android_main().join("res/xml").join(format!("{name}.xml"));
    without_comments(
        &std::fs::read_to_string(&file)
            .unwrap_or_else(|error| panic!("{} could not be read: {error}", file.display())),
    )
}

/// What one section of a rules file holds, between its opening and closing tags: only when the
/// file holds exactly one section of that name, opened as `<section>` and closed as `</section>`,
/// so a second section is never passed over.
fn rules_section<'a>(document: &'a str, section: &str) -> Option<&'a str> {
    let closing = format!("</{section}>");
    if document.matches(&format!("<{section}")).count() != 1
        || document.matches(&closing).count() != 1
    {
        return None;
    }
    document
        .split(&format!("<{section}>"))
        .nth(1)
        .and_then(|rest| rest.split(&closing).next())
}

/// The three sections of the application's rules, each as the name of its file, the file's text
/// and the section's tag.
fn android_rule_sections<'a>(
    extraction: &'a str,
    full_backup: &'a str,
) -> [(&'static str, &'a str, &'static str); 3] {
    [
        ("data extraction rules", extraction, "cloud-backup"),
        ("data extraction rules", extraction, "device-transfer"),
        ("full backup rules", full_backup, "full-backup-content"),
    ]
}

/// The text of each `<exclude>` element in a section's body, between its name and its closing `>`.
/// The name ends at white space: the platform matches it exactly and ignores `<excludes ...>` or
/// `<exclude-all ...>`, so they are no exclude here.
fn excludes(body: &str) -> impl Iterator<Item = &str> {
    body.split("<exclude")
        .skip(1)
        .filter(|element| element.starts_with(char::is_whitespace))
        .map(|element| element.split('>').next().unwrap_or_default())
}

/// KR-REQ-13.17: "Take a photo" opens the camera on Android. The page's file input asks for the
/// camera, and the WebView's file chooser opens it only after it finds an application that answers
/// the image-capture action. The application targets Android 11 or later, where an application sees
/// the apps its own manifest names and only a few others, such as some system apps, so without this
/// entry, from Android 11 on, package visibility can hide camera apps and make 'Take a photo' open a
/// picker in place of the camera.
#[test]
fn the_android_manifest_names_the_image_capture_action_so_take_a_photo_finds_the_camera() {
    let manifest =
        std::fs::read_to_string(crate_root().join("gen/android/app/src/main/AndroidManifest.xml"))
            .expect("the application's manifest can be read");
    // What the manifest declares, with its comments taken out: the action's name in a comment that
    // explains the entry is not the entry.
    let declared = without_comments(&manifest);
    // The actions of every intent that a `<queries>` element lists.
    let queried: Vec<&str> = declared
        .split("<queries>")
        .skip(1)
        .filter_map(|element| element.split("</queries>").next())
        .flat_map(|element| element.split("<intent>").skip(1))
        .filter_map(|entry| entry.split("</intent>").next())
        .flat_map(|entry| entry.split("<action").skip(1))
        .filter_map(|action| action.split("android:name=\"").nth(1))
        .filter_map(|name| name.split('"').next())
        .collect();
    assert!(
        queried.contains(&"android.media.action.IMAGE_CAPTURE"),
        "no `<queries>` intent names android.media.action.IMAGE_CAPTURE, so, from Android 11 on, package visibility can hide camera apps and make \"Take a photo\" open a picker in place of the camera: {queried:?}"
    );
}

/// KR-REQ-13.17: the photos "Take a photo" leaves are not copied off the phone. The WebView's
/// camera path makes a file in the application's Pictures folder under its external files before the
/// camera opens, and Auto Backup and a device transfer copy that folder unless the application's
/// rules leave it out. The manifest names both rules files (Android 12 and later read the first,
/// earlier versions the second), and each keeps the folder out in every copy it governs: by
/// excluding it, or by excluding the external files whole, which hold it.
#[test]
fn the_android_manifest_keeps_the_camera_photos_out_of_backup_and_device_transfer() {
    // Whether one section of a rules file keeps the Pictures folder of the external files out.
    let keeps_the_photos_out = |document: &str, section: &str| -> bool {
        rules_section(document, section).is_some_and(|body| {
            excludes(body).any(|element| {
                attribute(element, "domain") == Some("external")
                    && matches!(attribute(element, "path"), Some("Pictures" | "."))
            })
        })
    };
    let extraction = android_rules("dataExtractionRules");
    for section in ["cloud-backup", "device-transfer"] {
        assert!(
            keeps_the_photos_out(&extraction, section),
            "the data extraction rules do not exclude the external Pictures folder from {section}, so a photo taken for an attachment can be copied off the phone"
        );
    }
    assert!(
        keeps_the_photos_out(&android_rules("fullBackupContent"), "full-backup-content"),
        "the full backup rules do not exclude the external Pictures folder, so a photo taken for an attachment can be copied off the phone"
    );
}

/// The domains that a backup or a transfer reads an application's data from, as the platform
/// names them (https://developer.android.com/guide/topics/data/autobackup#xml-include-exclude):
/// the application's data directory, its files, databases and shared preferences, its external
/// files, and the same four in device-protected storage. The data directory's own rule does not
/// reach the other domains, because each domain is read from its own directory.
const ANDROID_BACKUP_DOMAINS: [&str; 9] = [
    "root",
    "file",
    "database",
    "sharedpref",
    "external",
    "device_root",
    "device_file",
    "device_database",
    "device_sharedpref",
];

/// Nothing of what the application keeps goes into a cloud backup or onto another phone: what it
/// holds of the person's pairings is bound to this phone's keys and is of no use, or harm, on
/// another, and the rest is the person's own text. The manifest states that the application takes
/// no backup, and still names both rules files, because a transfer from device to device can
/// ignore the attribute, and Android 12 and later govern that transfer by the data extraction
/// rules.
#[test]
fn the_android_manifest_states_no_backup_and_names_both_rules_files() {
    let application = android_application();
    assert_eq!(
        attribute(&application, "android:allowBackup"),
        Some("false"),
        "the application does not state that it takes no backup"
    );
    for (attribute_name, rules) in [
        ("dataExtractionRules", "data_extraction_rules"),
        ("fullBackupContent", "backup_rules"),
    ] {
        assert_eq!(
            attribute(&application, &format!("android:{attribute_name}")),
            Some(format!("@xml/{rules}").as_str()),
            "the application does not name its {rules} file"
        );
        assert!(
            !android_rules(attribute_name).is_empty(),
            "the {rules} file is empty"
        );
    }
}

/// Each section of each rules file excludes each domain whole, so no copy of any kind, on any
/// version, takes a file of the application's. A section that is missing is a copy with no rules,
/// which takes everything, so it is held to the same rule.
#[test]
fn each_section_of_the_android_rules_excludes_every_domain_whole() {
    let extraction = android_rules("dataExtractionRules");
    let full_backup = android_rules("fullBackupContent");
    for (file, document, section) in android_rule_sections(&extraction, &full_backup) {
        let body = rules_section(document, section);
        assert!(
            body.is_some(),
            "the {file} do not hold the <{section}> section exactly once, so what a copy of that kind takes is not read"
        );
        let left = domains_not_excluded(body.unwrap_or_default());
        assert!(
            left.is_empty(),
            "the {file} do not exclude these domains whole from {section}, so what the application keeps there can be copied off the phone: {left:?}"
        );
    }
}

/// The domains that a section's body does not exclude whole.
fn domains_not_excluded(body: &str) -> Vec<&'static str> {
    ANDROID_BACKUP_DOMAINS
        .into_iter()
        .filter(|domain| {
            !excludes(body).any(|element| {
                attribute(element, "domain") == Some(*domain)
                    && attribute(element, "path") == Some(".")
            })
        })
        .collect()
}

/// A rules file that excludes every domain whole except the data directory's, which it writes
/// inside a comment that opens as `opening`, followed by the rest of the comment.
fn rules_hiding_the_root_exclusion(opening: &str) -> String {
    let mut rules = String::from("<data-extraction-rules>\n  <cloud-backup>\n");
    for domain in ANDROID_BACKUP_DOMAINS {
        if domain == "root" {
            rules.push_str(&format!(
                "    {opening}\n    <exclude domain=\"root\" path=\".\" />\n    -->\n"
            ));
        } else {
            rules.push_str(&format!("    <exclude domain=\"{domain}\" path=\".\" />\n"));
        }
    }
    rules.push_str("  </cloud-backup>\n</data-extraction-rules>\n");
    rules
}

/// The domains that the cases find unexcluded in a file's cloud backup section once its comments
/// are taken out.
fn domains_left_in_cloud_backup(file: &str) -> Vec<&'static str> {
    let document = without_comments(file);
    let body = rules_section(&document, "cloud-backup")
        .expect("the file holds its cloud backup section exactly once");
    domains_not_excluded(body)
}

/// A comment that opens as `<!-->` does not close at its opening: it runs to the next `-->`, so an
/// exclusion written after it is inside the comment and the platform reads no rule from it. A
/// file that excludes a domain only so leaves it unexcluded, and the case that holds every domain
/// excluded fails on it.
#[test]
fn a_domain_excluded_inside_a_comment_that_opens_as_an_end_is_not_excluded() {
    assert_eq!(
        domains_left_in_cloud_backup(&rules_hiding_the_root_exclusion("<!-->")),
        ["root"],
        "an exclusion after a comment's opening <!--> is read as a rule, though the comment runs on to its end"
    );
}

/// A comment that opens as `<!--->` does not close at its opening either.
#[test]
fn a_domain_excluded_inside_a_comment_that_opens_as_a_dash_and_an_end_is_not_excluded() {
    assert_eq!(
        domains_left_in_cloud_backup(&rules_hiding_the_root_exclusion("<!--->")),
        ["root"],
        "an exclusion after a comment's opening <!---> is read as a rule, though the comment runs on to its end"
    );
}

/// The cases read the rules files as text, so a file is held to the forms that reading takes for
/// what they are: no CDATA section, declaration or processing instruction besides the file's own
/// declaration, no single-quoted attribute, no white space around an `=`, an
/// element named `exclude` and nothing that only begins so, an exclude that holds a domain and a
/// path and no other attribute, and each section once. A file in another form fails here, in words
/// that say so, and is written in the accepted form.
#[test]
fn the_android_rules_files_are_written_in_the_forms_the_cases_read() {
    let extraction = android_rules("dataExtractionRules");
    let full_backup = android_rules("fullBackupContent");
    for (file, document) in [
        ("data extraction rules", &extraction),
        ("full backup rules", &full_backup),
    ] {
        let forms = unread_forms(document);
        assert!(
            forms.is_empty(),
            "the {file} hold a form that is not accepted, because the cases would read it as something else: {forms:?}"
        );
    }
    for (file, document, section) in android_rule_sections(&extraction, &full_backup) {
        assert!(
            rules_section(document, section).is_some(),
            "the {file} do not hold the <{section}> section exactly once: this form is not accepted"
        );
    }
}

/// An include in a rules file offers a path to a copy, and nothing of the application is offered
/// to a copy, so no rules file includes anything.
#[test]
fn no_android_rules_file_includes_anything() {
    for attribute_name in ["dataExtractionRules", "fullBackupContent"] {
        assert!(
            !android_rules(attribute_name).contains("<include"),
            "the {attribute_name} file holds an include, which offers a path to a copy: nothing of the application is offered to a copy"
        );
    }
}

/// The names of the two rules files that the manifest names.
const ANDROID_RULES_FILES: [&str; 2] = ["data_extraction_rules.xml", "backup_rules.xml"];

/// Every file under a folder, at any depth, that is called `name`. A link is a file here and is not
/// followed, so a link called `name` counts and no link leads the walk out of the folder.
fn files_called(folder: &Path, name: &str, found: &mut Vec<PathBuf>) {
    let entries = std::fs::read_dir(folder)
        .unwrap_or_else(|error| panic!("{} could not be read: {error}", folder.display()));
    for entry in entries {
        let entry = entry.expect("an entry of the folder can be read");
        if entry
            .file_type()
            .expect("the type of an entry can be read")
            .is_dir()
        {
            files_called(&entry.path(), name, found);
        } else if entry.file_name() == name {
            found.push(entry.path());
        }
    }
}

/// The platform reads a rules file from the resources of every source set that the build merges, and
/// from a folder for a later version of the platform before one for all versions, so a second file
/// of the same name would win where no case reads it. The application's source sets hold exactly
/// one file of each name, the one in `res/xml` of the main source set that the other cases read.
#[test]
fn the_android_source_sets_hold_one_file_of_each_rules_file_name() {
    let sources = crate_root().join("gen/android/app/src");
    for name in ANDROID_RULES_FILES {
        let mut found = Vec::new();
        files_called(&sources, name, &mut found);
        assert_eq!(
            found,
            [android_main().join("res/xml").join(name)],
            "the source sets hold these files called {name}, and only the one in res/xml of the main source set is read by the cases: a copy elsewhere can win on the platform"
        );
    }
}

/// The scan reads each way a file can write a floor, so a floor written another way is held to the
/// baseline like any other and is never passed over.
#[test]
fn the_floor_scan_reads_each_way_a_file_can_write_a_floor() {
    let read = |name: &str, text: &str| -> Vec<(Floor, Version)> {
        floors_in(name, text)
            .into_iter()
            .map(|(_, platform, value)| (platform, version_in(&value).expect("a readable version")))
            .collect()
    };
    for text in [
        "minSdk = 24",
        "minSdk=24",
        "    minSdk = 24 // a comment",
        "minSdkVersion 24",
        "minSdkVersion = 24",
    ] {
        assert_eq!(
            read("build.gradle.kts", text),
            [(Floor::Android, (24, 0, 0))],
            "{text}"
        );
    }
    assert!(read("build.gradle.kts", "minSdkPreview = 24").is_empty());
    for text in [
        "IPHONEOS_DEPLOYMENT_TARGET = 16.0;",
        "IPHONEOS_DEPLOYMENT_TARGET=16.0;",
        "\t\t\t\tIPHONEOS_DEPLOYMENT_TARGET =  16.0 ;",
    ] {
        assert_eq!(
            read("project.pbxproj", text),
            [(Floor::Ios, (16, 0, 0))],
            "{text}"
        );
    }
    assert_eq!(
        read("project.pbxproj", "MACOSX_DEPLOYMENT_TARGET = 13.3.1;"),
        [(Floor::Macos, (13, 3, 1))]
    );
    for text in [
        ".iOS(.v14)",
        ".iOS(\"14.0\")",
        ".iOS(SupportedPlatform.IOSVersion.v14)",
    ] {
        assert_eq!(
            read("Package.swift", text),
            [(Floor::Ios, (14, 0, 0))],
            "{text}"
        );
    }
    assert_eq!(
        read("Package.swift", ".macOS(.v10_13)"),
        [(Floor::Macos, (10, 13, 0))]
    );
    for text in [
        "platform :ios, '14.0'",
        "platform :ios,'14.0'",
        "platform  :ios ,  '14.0'",
    ] {
        assert_eq!(read("Podfile", text), [(Floor::Ios, (14, 0, 0))], "{text}");
    }
    assert_eq!(
        read(
            "project.yml",
            "options:\n  deploymentTarget:\n    iOS: 14.0\n    macOS: 12.0\n  other: 1\n"
        ),
        [(Floor::Ios, (14, 0, 0)), (Floor::Macos, (12, 0, 0))]
    );
    // A floor written as a build setting beside a correct deployment target.
    assert_eq!(
        read(
            "project.yml",
            "options:\n  deploymentTarget:\n    iOS: 17.0\nsettings:\n  base:\n    IPHONEOS_DEPLOYMENT_TARGET: 16.0\n"
        ),
        [(Floor::Ios, (17, 0, 0)), (Floor::Ios, (16, 0, 0))]
    );
    // A comment that holds a setting's name is not a floor, and a comment after a value is not part of it.
    assert_eq!(
        read(
            "project.yml",
            "# IPHONEOS_DEPLOYMENT_TARGET comes from deploymentTarget\noptions:\n  deploymentTarget:\n    iOS: 17.0 # the baseline\nsettings:\n  base:\n    # MACOSX_DEPLOYMENT_TARGET: 10.0\n    IPHONEOS_DEPLOYMENT_TARGET: 17.0 # the same\n"
        ),
        [(Floor::Ios, (17, 0, 0)), (Floor::Ios, (17, 0, 0))]
    );
    // A target's own override, nested deeper, beside a correct global floor, and a later key at the
    // same depth that is not a floor.
    assert_eq!(
        read(
            "project.yml",
            "options:\n  deploymentTarget:\n    iOS: 17.0\ntargets:\n  App:\n    deploymentTarget:\n      iOS: 16.0\n    settings:\n      base:\n        X: 1\n"
        ),
        [(Floor::Ios, (17, 0, 0)), (Floor::Ios, (16, 0, 0))]
    );
    // A key and its value on one line, or on two.
    assert_eq!(
        read(
            "Info.plist",
            "<key>MinimumOSVersion</key><string>16.0</string>"
        ),
        [(Floor::Ios, (16, 0, 0))]
    );
    assert_eq!(
        read(
            "Info.plist",
            "<dict>\n\t<key>LSMinimumSystemVersion</key>\n\t<string>12.0</string>\n</dict>"
        ),
        [(Floor::Macos, (12, 0, 0))]
    );
    // A baseline written with a patch is not the baseline.
    assert_eq!(version_in("17.0.1"), Some((17, 0, 1)));
    assert_ne!(version_in("17.0.1"), Some(Floor::Ios.baseline()));
    assert_eq!(version_in("17"), Some(Floor::Ios.baseline()));
    for unreadable in ["", "latest", "17.beta", "17.0.1.2", ".vX"] {
        assert_eq!(version_in(unreadable), None, "{unreadable:?}");
    }
}

/// A floor that is declared and cannot be read is a failure, not a floor the scan passes over.
#[test]
#[should_panic(expected = "no version in")]
fn a_floor_the_scan_cannot_read_stops_it() {
    let found = floors_in(
        "project.pbxproj",
        "IPHONEOS_DEPLOYMENT_TARGET = $(KR_FLOOR);",
    );
    assert_eq!(found.len(), 1);
    let (line, platform, value) = &found[0];
    declared("project.pbxproj", *line, *platform, value);
}

/// A quiet item is ended by the narrow cancel, and only the commands of the item perform it: no
/// other command of the page cancels a question, whether it names the method or performs it
/// natively. Each of the three is bound to the link of the session it names.
#[test]
fn only_the_link_item_commands_cancel_a_question_and_each_is_bound_to_its_session() {
    use kr_protocol::method::Method;

    let cancelling: Vec<&str> = NAMED_COMMANDS
        .iter()
        .filter(|(_, method)| *method == Some(Method::QuestionCancel))
        .map(|(command, _)| *command)
        .chain(
            NATIVE_METHODS
                .iter()
                .filter(|(_, methods)| methods.contains(&Method::QuestionCancel))
                .map(|(command, _)| *command),
        )
        .collect();
    assert_eq!(
        cancelling,
        ["link_item_open", "link_item_dismiss"],
        "only an open and a dismissal of a quiet item cancel a question"
    );
    for command in ["link_item_view", "link_item_open", "link_item_dismiss"] {
        assert!(
            SESSION_BOUND_COMMANDS.contains(&command),
            "{command} is bound to the link of its session"
        );
        assert!(
            NAMED_COMMANDS
                .iter()
                .any(|(name, method)| *name == command && method.is_none()),
            "{command} names no method of its own: it performs the methods it lists natively"
        );
    }
}

/// A deployment target written on one line is a form the scan does not read, so it stops the scan.
#[test]
#[should_panic(expected = "written on one line")]
fn a_deployment_target_written_on_one_line_stops_the_scan() {
    floors_in(
        "project.yml",
        "targets:\n  App:\n    deploymentTarget: \"16.0\"\n",
    );
}
