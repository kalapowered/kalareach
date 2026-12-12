//! Paired reads against disposable local generations. The lists and versions belong to the
//! test. These checks provide no evidence of an upstream menu or the effect of Enter.

use super::*;
use kr_e2e_agents::build::quote;
use kr_plugin_sdk::package::{CONNECTOR_FILE, MANIFEST_FILE};
use kr_protocol::agent::{
    AgentCommandsParams, AgentCommandsResult, AgentTerminalCommandsParams,
    AgentTerminalCommandsResult, AgentTerminalCommandsState,
};
use kr_protocol::authority::{EffectClass, RequiredRight};
use kr_protocol::broker::IntegrationMode;
use kr_protocol::rights::ActionRight;
use kr_protocol::sharing::{
    GrantHeldParams, GrantHeldResult, GrantRedeemParams, GrantRedeemResult,
};
use serde_json::{Value, json};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Case {
    Gateway,
    Bridge,
    Newer,
    Undeclared,
}

impl Case {
    fn commands(self) -> Option<Value> {
        match self {
            Self::Undeclared => None,
            Self::Bridge => Some(json!([
                {"name":"help", "summary":"Show bridge shortcuts."},
                {"name":"compact", "summary":"Shorten the test transcript."}
            ])),
            Self::Gateway | Self::Newer => Some(json!([
                {"name":"status", "summary":"Show the test status."},
                {"name":"help", "summary":"Show gateway shortcuts."}
            ])),
        }
    }

    fn mode(self) -> IntegrationMode {
        match self {
            Self::Newer => IntegrationMode::NativeTerminal,
            Self::Bridge => IntegrationMode::NativeBridge,
            Self::Gateway | Self::Undeclared => IntegrationMode::Gateway,
        }
    }
}

fn digest(path: &Path) -> PayloadDigest {
    PayloadDigest::of(&std::fs::read(path).expect("test file"))
}

// Only the private copy gets a declaration. Preserve all original payload checks and grants.
fn copy_package(source: &Path, dest: &Path, case: Case) -> PluginManifest {
    let original = std::fs::read(source.join(MANIFEST_FILE)).expect("bundled manifest");
    let manifest: PluginManifest = serde_json::from_slice(&original).expect("manifest");
    let mut document: Value = serde_json::from_slice(&original).expect("manifest JSON");
    for (payload, entry) in manifest
        .payloads
        .iter()
        .zip(document["payloads"].as_array_mut().expect("payloads"))
    {
        let path = payload.path.as_str();
        let mut bytes = std::fs::read(source.join(path)).expect("payload");
        assert_eq!(PayloadDigest::of(&bytes), payload.digest);
        if path == CONNECTOR_FILE {
            let mut table: Value = serde_json::from_slice(&bytes).expect("connector");
            assert!(table.get("terminal_commands").is_none());
            if let Some(list) = case.commands() {
                table["terminal_commands"] = list;
                bytes = serde_json::to_vec(&table).expect("test table");
                entry["digest"] = json!(PayloadDigest::of(&bytes));
                entry["size_bytes"] = json!(bytes.len().to_string());
            }
        }
        let file = dest.join(path);
        std::fs::create_dir_all(file.parent().expect("payload directory")).expect("directory");
        std::fs::write(file, bytes).expect("copy payload");
    }
    document["sdk_range"] = json!(">=0.1.14, <0.2.0");
    std::fs::write(
        dest.join(MANIFEST_FILE),
        serde_json::to_vec(&document).expect("manifest"),
    )
    .expect("test manifest");
    let copy: PluginManifest = serde_json::from_value(document).expect("test manifest");
    assert_eq!(package::grant_of(&copy), package::grant_of(&manifest));
    copy
}

fn host<'a>(ctx: &'a Context, case: Case, image: &Path) -> Host<'a> {
    let bridge = case == Case::Bridge;
    let source = if bridge {
        claude_recipe::claude_code_package()
    } else {
        ctx.subject.package().expect("bundled Codex").to_owned()
    };
    let dest = ctx.run.root().join("test-package");
    let package = copy_package(&source, &dest, case);
    let plugin = PluginId::new(package.plugin_id().to_string()).expect("test plugin");
    let version = match case {
        Case::Bridge => claude_recipe::CLAUDE_VERSION,
        Case::Newer => "0.156.1",
        _ => fixture::GATEWAY_QUALIFIED_VERSION,
    };
    let build = QualifiedBuild {
        application: Label::new(if bridge { "claude-code" } else { "codex" }).expect("application"),
        distribution: Label::new("test stand-in").expect("distribution"),
        version: kr_plugin_sdk::version::PackageVersion::parse(version).expect("version"),
        os: OperatingSystem::Linux,
        architecture: if cfg!(target_arch = "aarch64") {
            Architecture::Aarch64
        } else {
            Architecture::X86_64
        },
        executable_digest: digest(image),
    };
    Host::start_prepared(
        &ctx.run,
        &HostOptions {
            shell_packages: Some(ctx.shell.prefix.clone()),
        },
        &Preparation {
            application: bridge.then(claude_recipe::claude_application),
            command_integrations: if ctx.manual {
                Vec::new()
            } else {
                vec![plugin.to_string()]
            },
            ..Preparation::default()
        },
        |environment| {
            ctx.runtime.block_on(async {
                let home = generation_source(environment);
                std::fs::create_dir_all(&home).expect("generation directory");
                let expected = digest(&dest.join(MANIFEST_FILE));
                let generation = generations::Generation::build(
                    &home,
                    generations::GenerationSpec {
                        package: Some(dest),
                        builds: vec![build],
                        ..Default::default()
                    },
                )
                .await;
                let installed = install_published(
                    environment.state_dir(),
                    environment.environment_id(),
                    (
                        generations::directory_url(&generation.metadata_dir()),
                        generations::directory_url(&generation.targets_dir()),
                        generation.root_bytes(),
                    ),
                    &plugin,
                    &package.version.to_string(),
                    package::grant_of(&package),
                )
                .await
                .expect("local test package");
                assert_eq!(installed, expected);
            })
        },
    )
}

// The existing native hook selects a thread. The shell keeps the terminal raw until the
// read finishes. A single byte, including a control key, makes the size check fail.
fn bridge_script(ctx: &Context, thread: &str) -> PathBuf {
    let script = turn_end::PRELUDE
        .replace(
            "@HOOK@",
            &quote(&ctx.run.binary("kr-hook").display().to_string()),
        )
        .replace("@T1@", &quote(thread))
        .replace("@T2@", "''");
    let path = ctx.run.root().join("bridge-read.sh");
    std::fs::write(
        &path,
        script
            + r#"
stty raw -echo min 0 time 10 || exit 5
start first direct
feed first "$(payload "$t1" SessionStart ',"source":"startup"')"
wait_for read_done
timeout --foreground 4 dd bs=1 count=1 of=seen 2>/dev/null
rc=$?
if [ "$rc" -eq 0 ] && [ -f seen ] && [ ! -s seen ]; then say pty=quiet; else say pty=input; fi
wait_for finish
"#,
    )
    .expect("script");
    path
}

fn check_reads(
    ctx: &Context,
    remote: &Remote,
    subject: AgentSubject,
    binding: &AgentBindingState,
    case: Case,
) {
    let legacy = || {
        let old: AgentCommandsResult = ctx
            .runtime
            .block_on(remote.read(Method::AgentCommands, &AgentCommandsParams { subject }))
            .expect("legacy read");
        assert_eq!(&old.binding, binding);
        assert!(old.commands.is_empty());
    };
    for method in [Method::AgentCommands, Method::AgentTerminalCommands] {
        assert_eq!(method.entry().effect, EffectClass::Read);
        assert_eq!(
            method.entry().required_rights,
            &[RequiredRight::right(ActionRight::SessionView)]
        );
    }
    legacy();
    let result: AgentTerminalCommandsResult = ctx
        .runtime
        .block_on(remote.read(
            Method::AgentTerminalCommands,
            &AgentTerminalCommandsParams { subject },
        ))
        .expect("paired command read");
    assert_eq!(&result.binding, binding);
    match case {
        Case::Undeclared => {
            assert_eq!(result.state, AgentTerminalCommandsState::NoneDeclared);
            assert!(result.commands.is_empty());
        }
        Case::Newer => {
            assert_eq!(result.state, AgentTerminalCommandsState::BuildNotQualified);
            assert!(result.commands.is_empty());
        }
        Case::Gateway | Case::Bridge => {
            assert_eq!(result.state, AgentTerminalCommandsState::Listed);
            assert!(!result.commands.is_empty());
            assert_eq!(json!(result.commands), case.commands().expect("declared"));
        }
    }
    legacy();
}

fn invite_viewer(
    ctx: &Context,
    host: &Host<'_>,
    owner: &Remote,
    id: SessionId,
) -> (Device, Remote) {
    let device = ctx
        .runtime
        .block_on(Device::create("viewer", &ctx.run.root().join("v")));
    let (paired, viewer) = ceremony::pair_guest(host, owner, &device, &ctx.runtime, "15");
    let display = host
        .live_sessions()
        .iter()
        .find(|s| s["session_id"] == id.to_string())
        .and_then(|s| s["display_number"].as_u64())
        .expect("shared session")
        .to_string();
    // A fixed 15-minute share would outlast the remaining time on this guest pairing.
    let issued = host.kr_json(&[
        "share",
        "invite",
        &display,
        "--to",
        &paired.device_id.to_string(),
        "--role",
        "viewer",
        "--for",
        "pairing",
        "--yes",
    ]);
    assert_eq!(issued["actions"], json!(["session.view"]));
    (device, viewer)
}

fn accept_view(ctx: &Context, viewer: &Remote, subject: AgentSubject) {
    let pending: GrantHeldResult = ctx
        .runtime
        .block_on(viewer.read(
            Method::GrantHeld,
            &GrantHeldParams {
                offers_after: Nullable::null(),
                shares_after: Nullable::null(),
            },
        ))
        .expect("guest offers");
    assert!(pending.shares.is_empty() && !pending.shares_more);
    assert_eq!(pending.offers.len(), 1);
    assert!(!pending.offers_more);
    let offer = &pending.offers[0];
    assert_eq!(offer.session_id, subject.session_id);
    assert!(!offer.includes_live_screen);
    let refused = ctx
        .runtime
        .block_on(viewer.read::<_, AgentTerminalCommandsResult>(
            Method::AgentTerminalCommands,
            &AgentTerminalCommandsParams { subject },
        ))
        .expect_err("unaccepted share");
    assert_eq!(refused.refusal(), Some(ErrorCode::PermissionDenied));
    let accepted: GrantRedeemResult = ctx
        .runtime
        .block_on(viewer.mutate_environment(
            Method::GrantRedeem,
            &GrantRedeemParams {
                invitation_id: offer.invitation_id,
            },
        ))
        .expect("accept session view");
    assert_eq!(accepted.invitation_id, offer.invitation_id);
    assert_eq!(accepted.grant.grant_id, offer.grant_id);
    assert_eq!(accepted.grant.actions, offer.actions);
    assert_eq!(
        accepted.grant.session_selector,
        kr_protocol::grant::SessionSelector::These {
            session_ids: [subject.session_id].into_iter().collect(),
        }
    );
    assert!(!accepted.grant.history.include_live_screen);
    assert_eq!(accepted.grant.actions.len(), 1);
    assert!(accepted.grant.permits(ActionRight::SessionView));
}

fn paired(case: Case) {
    assert_eq!(
        std::env::var("KR_PAIRED_COMMANDS_OFFLINE").as_deref(),
        Ok("1")
    );
    assert!(std::env::vars_os().all(|(key, _)| !key.to_string_lossy().starts_with("KR_AGENTS_")));
    let shell = shells::managed_zsh().expect("managed zsh");
    let mut ctx = Context::new(
        shell,
        Route::StandIn,
        Run::start("paired-commands"),
        runtime(),
    );
    ctx.claude_code = (case == Case::Bridge).then_some(claude_recipe::Program::Shell);
    ctx.upgrade = case == Case::Newer;
    ctx.manual = ctx.upgrade;
    ctx.place();
    let image = if ctx.upgrade {
        let installation = ctx.installation.as_ref().expect("installation");
        let prefix = ctx.newer_prefix.as_ref().expect("newer prefix");
        installation
            .upgrade(&ctx.run, prefix)
            .expect("switch to newer stand-in");
        installation
            .names(&ctx.run, prefix)
            .expect("newer build in place");
        &ctx.newer.as_ref().expect("newer stand-in").0
    } else {
        &ctx.executable
    };
    let before = digest(image);
    let host = host(&ctx, case, image);
    let (_device, _paired, remote) = ctx.pair(&host);
    let person = Person::enters(
        &ctx,
        &host,
        &ctx.stand_in_variables("write-the-record,keep-reading,stay", &[]),
        &[],
    );
    let (_guest, viewer) = invite_viewer(&ctx, &host, &remote, person.session_id);
    let thread = kr_ipc::new_uuid().to_string();
    let mut reader = (case == Case::Bridge).then(|| Fifo::made_in(&ctx, "f").reader(&ctx));
    let script = (case == Case::Bridge).then(|| bridge_script(&ctx, &thread));
    person
        .reads_the_environment(&person.expected)
        .expect("shell environment");
    host.agent_is_a_stand_in();
    host.agent_starts();
    ctx.checks_the_placed_files();
    if ctx.upgrade {
        ctx.installation
            .as_ref()
            .expect("installation")
            .names(&ctx.run, ctx.newer_prefix.as_ref().expect("newer prefix"))
            .expect("checked path to newer build");
    }
    if let Some(file) = script {
        person.types(&format!("claude {}", quote(&file.display().to_string())));
        let pipe = reader.as_mut().expect("script pipe");
        assert_eq!(
            turn_end::line_starting(pipe, "registration=", "launch"),
            "registration=set"
        );
        assert!(
            turn_end::line_starting(pipe, "first ", "hook").starts_with("first exit=0 stderr=0 ")
        );
    } else {
        person.types("codex");
        person.sees(
            if ctx.manual {
                RAN_AS_TYPED
            } else {
                "TUI: thread/started"
            },
            "stand-in starts",
        );
    }
    let id = person.session_id;
    let announced = ctx.instances_until(&remote, id, "one bound agent", |answer| {
        answer.agent_instances.instances.len() == 1
    });
    let instance = &announced.agent_instances.instances[0];
    assert_eq!(instance.mode, case.mode());
    assert_eq!(
        instance
            .plugin_id
            .0
            .as_ref()
            .expect("bound package")
            .to_string(),
        if case == Case::Bridge {
            "kalareach/claude-code"
        } else {
            "kalareach/codex"
        }
    );
    let worker = u32::try_from(ctx.run.worker_of(&id.to_string()).pid.get()).expect("worker pid");
    let mapped = || {
        process_mapping_within(
            worker,
            inode_of(image),
            case.mode().uses_gateway().then_some("--remote"),
            &[worker],
            &mut Vec::new(),
        )
        .expect("stand-in image")
    };
    let process = mapped();
    let app = instance.application_instance_id;
    let binding = ctx.binding_until(&remote, id, app, "idle binding", |state| {
        state.turn_id.0.is_none()
            && match case {
                Case::Bridge => thread_of(state).as_deref() == Some(thread.as_str()),
                Case::Newer => true,
                _ => state.thread_id.0.is_some() && unsuspended(state),
            }
    });
    assert_eq!(binding.mode, case.mode());
    let identity = || capability_identity(&ctx, &remote, id, app).expect("capability identity");
    let evidence = identity();
    assert_eq!(evidence.2, binding.binding_revision);
    if case.mode().uses_gateway() {
        let current = evidence.0.as_ref().expect("gateway identity");
        let package_digest = digest(&ctx.run.root().join("test-package").join(MANIFEST_FILE));
        assert_eq!(
            current.binary_digest.0,
            Some(Digest256::from_bytes(*before.as_bytes()))
        );
        assert_eq!(
            current.package_digest.0,
            Some(Digest256::from_bytes(*package_digest.as_bytes()))
        );
    }
    let upstream = || {
        if case.mode().uses_gateway() {
            let log = std::fs::read_to_string(received_by(&ctx)).expect("server log");
            assert!(
                log.contains("server started")
                    && log.contains("params thread/start ")
                    && !log.contains("params turn/start ")
            );
            Some(log)
        } else {
            None
        }
    };
    accept_view(&ctx, &viewer, subject(id, app));
    let server = upstream();
    let screen = person.window.screen();
    check_reads(&ctx, &remote, subject(id, app), &binding, case);
    check_reads(&ctx, &viewer, subject(id, app), &binding, case);
    if let Some(pipe) = &mut reader {
        turn_end::open_gate(&ctx, "read_done");
        assert_eq!(
            turn_end::line_starting(pipe, "pty=", "raw terminal input"),
            "pty=quiet"
        );
    } else {
        std::thread::sleep(Duration::from_millis(300));
    }
    assert_eq!(person.window.screen(), screen);
    assert_eq!(upstream(), server);
    assert_eq!(ctx.binding(&remote, id, app), binding);
    assert_eq!(
        ctx.instances(&remote, id).agent_instances,
        announced.agent_instances
    );
    ctx.checks_the_placed_files();
    assert_eq!(digest(image), before);
    assert_eq!(mapped(), process);
    assert_eq!(identity(), evidence);
    ctx.close(&host);
}

#[test]
#[ignore = "disposable Linux host and managed zsh required"]
fn gateway_list() {
    paired(Case::Gateway);
}

#[test]
#[ignore = "disposable Linux host and managed zsh required"]
fn bridge_list() {
    paired(Case::Bridge);
}

#[test]
#[ignore = "disposable Linux host and managed zsh required"]
fn newer_build() {
    paired(Case::Newer);
}

#[test]
#[ignore = "disposable Linux host and managed zsh required"]
fn undeclared_list() {
    paired(Case::Undeclared);
}
