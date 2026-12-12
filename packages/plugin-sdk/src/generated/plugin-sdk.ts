/* eslint-disable */
/**
 * Generated from schema/kalareach-plugin-sdk.schema.json. Do not edit.
 *
 * Rust is canonical: change the types in crates/kr-plugin-sdk, run
 * `cargo run -p kr-plugin-sdk --bin kr-plugin-sdk-gen`, then `pnpm -C packages/plugin-sdk generate`.
 */

/**
 * One pending resource the broker arbitrates and resolves exactly once.
 */
export type PendingResourceId = string
/**
 * The user-facing reason something is unavailable. One line, no control or bidirectional characters.
 */
export type DisabledReason = string
/**
 * A SHA-256 digest as 64 lower-case hexadecimal characters.
 */
export type PayloadDigest = string
/**
 * Current evidence for a versioned capability. Never permission.
 */
export type CapabilityRevision = string
/**
 * A plugin identifier from its manifest.
 */
export type PluginId = string
/**
 * The publisher that signs and maintains a package. Immutable for the package's life.
 */
export type PublisherId = string
/**
 * An exact semantic version, such as 1.4.0 or 2.0.0-rc.1.
 */
export type PackageVersion = string
/**
 * What makes a capability record stale.
 */
export type InvalidationTrigger =
  | 'binary_changed'
  | 'binding_changed'
  | 'schema_changed'
  | 'os_permission_changed'
  | 'desktop_generation_changed'
  | 'profile_changed'
/**
 * A short display name. One line, no control or bidirectional characters.
 */
export type Label = string
/**
 * How a package recognises the distribution an application was installed from.
 */
export type DistributionMatch =
  | {
      /**
       * The package name.
       */
      package: string
      registry: 'npm'
    }
  | {
      /**
       * The project name.
       */
      project: string
      registry: 'py_pi'
    }
  | {
      /**
       * The formula or cask name.
       */
      formula: string
      registry: 'homebrew'
    }
  | {
      /**
       * The crate name.
       */
      crate_name: string
      registry: 'cargo'
    }
  | {
      /**
       * The module path.
       */
      module: string
      registry: 'go_module'
    }
  | {
      /**
       * The package name.
       */
      package: string
      registry: 'deb'
    }
  | {
      /**
       * The bundle identifier.
       */
      bundle_id: string
      registry: 'mac_bundle'
    }
  | {
      /**
       * The package identifier.
       */
      package_id: string
      registry: 'windows_package'
    }
  | {
      /**
       * The image reference.
       */
      image: string
      registry: 'container_image'
    }
/**
 * A semantic version range, such as '>=0.1, <0.2'. An unbounded range is rejected.
 */
export type VersionRange = string
/**
 * A processor architecture a package supports.
 */
export type Architecture = 'x86_64' | 'aarch64'
/**
 * A kind of tool call that a person may allow once. The protocol has three more (`think`,
 * `switch_mode` and `other`), which can only be declined.
 */
export type AcpToolKind = 'read' | 'search' | 'edit' | 'delete' | 'move' | 'execute' | 'fetch'
/**
 * One segment of a [`FieldPath`].
 */
export type FieldSegment =
  | {
      /**
       * The member name.
       */
      name: string
      type: 'member'
    }
  | {
      /**
       * The zero-based index.
       */
      index: number
      type: 'index'
    }
/**
 * A native protocol method name in the connector's classification table.
 */
export type MethodName = string
/**
 * A scalar value a request may hold at a place: a string, a boolean or an integer.
 *
 * It is written as the JSON value itself. A number with a fraction, a null, an array and an
 * object are not scalars here, and a table that holds one does not read.
 */
export type ConditionValue = string | boolean | number
/**
 * What each value is.
 */
export type Shape =
  | {
      kind: 'object'
      /**
       * The members that may be there.
       */
      members: ShapeMember[]
    }
  | {
      kind: 'map'
      values: Shape
    }
  | {
      items: Shape1
      kind: 'array'
    }
  | {
      kind: 'text'
      /**
       * The most bytes.
       */
      max_bytes: number
    }
  | {
      kind: 'boolean'
    }
  | {
      kind: 'number'
    }
  | {
      kind: 'exact'
      /**
       * The text.
       */
      value: string
    }
  | {
      kind: 'directory_name'
    }
  | {
      kind: 'record_path'
    }
  | {
      kind: 'command_handler'
    }
  | {
      kind: 'stdio_server'
    }
/**
 * What each item is.
 */
export type Shape1 =
  | {
      kind: 'object'
      /**
       * The members that may be there.
       */
      members: ShapeMember[]
    }
  | {
      kind: 'map'
      values: Shape
    }
  | {
      items: Shape1
      kind: 'array'
    }
  | {
      kind: 'text'
      /**
       * The most bytes.
       */
      max_bytes: number
    }
  | {
      kind: 'boolean'
    }
  | {
      kind: 'number'
    }
  | {
      kind: 'exact'
      /**
       * The text.
       */
      value: string
    }
  | {
      kind: 'directory_name'
    }
  | {
      kind: 'record_path'
    }
  | {
      kind: 'command_handler'
    }
  | {
      kind: 'stdio_server'
    }
/**
 * The package summary. One line, no control or bidirectional characters.
 */
export type Summary = string
/**
 * The inner predicate.
 */
export type Predicate1 =
  | {
      op: 'always'
    }
  | {
      op: 'never'
    }
  | {
      op: 'not'
      term: Predicate1
    }
  | {
      op: 'all'
      /**
       * The terms.
       */
      terms: Predicate[]
    }
  | {
      op: 'any'
      /**
       * The terms.
       */
      terms: Predicate[]
    }
  | {
      /**
       * The capability.
       */
      capability:
        | 'metadata.match'
        | 'presentation.declarative'
        | 'broker.semantic_events'
        | 'terminal.stream'
        | 'terminal.transcript_tail'
        | 'terminal.input'
        | 'filesystem.read'
        | 'network.outbound'
        | 'process.observe'
        | 'upstream.action'
        | 'approval.decode'
        | 'approval.respond'
        | 'native_bridge.install'
        | 'command_integration.launch'
        | 'launch.probe'
      op: 'capability'
      /**
       * The state it must be in.
       */
      state:
        | 'qualified_available'
        | 'version_qualified'
        | 'missing_installation'
        | 'permission_required'
        | 'incompatible'
        | 'temporarily_unavailable'
        | 'not_tested'
    }
  | {
      op: 'grant'
      /**
       * The right.
       */
      right:
        | 'session.view'
        | 'terminal.input'
        | 'terminal.geometry'
        | 'terminal.geometry.transfer'
        | 'terminal.palette'
        | 'agent.prompt'
        | 'agent.cancel'
        | 'agent.approval.respond'
        | 'question.respond'
        | 'files.read'
        | 'files.upload'
        | 'files.apply_diff'
        | 'project.create'
        | 'workspace.manage'
        | 'changeset.create'
        | 'session.create'
        | 'session.rename'
        | 'session.close'
        | 'session.share'
        | 'automation.manage'
        | 'host.manage'
        | 'voice.use'
    }
  | {
      op: 'binding'
      /**
       * The state.
       */
      state: 'bound' | 'upstream_busy' | 'awaiting_person' | 'disabled' | 'native_only_volatile'
    }
  | {
      /**
       * The node.
       */
      node_id: string
      op: 'node_present'
    }
  | {
      /**
       * The fact.
       */
      flag:
        | 'pending_approval'
        | 'draft_not_empty'
        | 'compact_layout'
        | 'transfer_in_progress'
        | 'holds_input_lease'
      op: 'flag'
    }
  | {
      op: 'pending_approval_for'
      /**
       * The upstream approval request.
       */
      request_id: string
    }
/**
 * One term of a visibility predicate.
 */
export type Predicate =
  | {
      op: 'always'
    }
  | {
      op: 'never'
    }
  | {
      op: 'not'
      term: Predicate1
    }
  | {
      op: 'all'
      /**
       * The terms.
       */
      terms: Predicate[]
    }
  | {
      op: 'any'
      /**
       * The terms.
       */
      terms: Predicate[]
    }
  | {
      /**
       * The capability.
       */
      capability:
        | 'metadata.match'
        | 'presentation.declarative'
        | 'broker.semantic_events'
        | 'terminal.stream'
        | 'terminal.transcript_tail'
        | 'terminal.input'
        | 'filesystem.read'
        | 'network.outbound'
        | 'process.observe'
        | 'upstream.action'
        | 'approval.decode'
        | 'approval.respond'
        | 'native_bridge.install'
        | 'command_integration.launch'
        | 'launch.probe'
      op: 'capability'
      /**
       * The state it must be in.
       */
      state:
        | 'qualified_available'
        | 'version_qualified'
        | 'missing_installation'
        | 'permission_required'
        | 'incompatible'
        | 'temporarily_unavailable'
        | 'not_tested'
    }
  | {
      op: 'grant'
      /**
       * The right.
       */
      right:
        | 'session.view'
        | 'terminal.input'
        | 'terminal.geometry'
        | 'terminal.geometry.transfer'
        | 'terminal.palette'
        | 'agent.prompt'
        | 'agent.cancel'
        | 'agent.approval.respond'
        | 'question.respond'
        | 'files.read'
        | 'files.upload'
        | 'files.apply_diff'
        | 'project.create'
        | 'workspace.manage'
        | 'changeset.create'
        | 'session.create'
        | 'session.rename'
        | 'session.close'
        | 'session.share'
        | 'automation.manage'
        | 'host.manage'
        | 'voice.use'
    }
  | {
      op: 'binding'
      /**
       * The state.
       */
      state: 'bound' | 'upstream_busy' | 'awaiting_person' | 'disabled' | 'native_only_volatile'
    }
  | {
      /**
       * The node.
       */
      node_id: string
      op: 'node_present'
    }
  | {
      /**
       * The fact.
       */
      flag:
        | 'pending_approval'
        | 'draft_not_empty'
        | 'compact_layout'
        | 'transfer_in_progress'
        | 'holds_input_lease'
      op: 'flag'
    }
  | {
      op: 'pending_approval_for'
      /**
       * The upstream approval request.
       */
      request_id: string
    }
/**
 * An operating system a package supports.
 */
export type OperatingSystem = 'linux' | 'mac_os' | 'windows'
/**
 * One piece of a terminal text template.
 */
export type TextSegment =
  | {
      /**
       * The text.
       */
      text: string
      type: 'literal'
    }
  | {
      /**
       * The parameter supplying the value.
       */
      parameter: string
      type: 'parameter'
    }
/**
 * One edit a native bridge installation makes.
 *
 * A recipe lists exact files, configuration edits, hashes, version requirements and the
 * operations that remove them again. Unrelated settings are preserved: the recipe names what it
 * adds, so removal can name the same thing.
 */
export type BridgeStep =
  | {
      /**
       * The path under the application's documented plugin directory.
       */
      destination: string
      /**
       * The digest of the installed bytes.
       */
      digest: string
      /**
       * The file inside the package.
       */
      source: string
      type: 'install_file'
    }
  | {
      /**
       * The configuration file under the application's documented directory.
       */
      file: string
      /**
       * The key path, as dotted members.
       */
      key: string
      type: 'add_configuration_key'
      /**
       * The value written, as JSON text.
       */
      value: string
    }
/**
 * One edit a native bridge removal undoes.
 *
 * Removal has its own vocabulary because it is not installation run backwards. Deleting a file the
 * recipe installed is safe; deleting a file it edited is not. Each step names exactly what it
 * undoes, so unrelated settings survive.
 */
export type BridgeRemoval =
  | {
      /**
       * The path under the application's documented plugin directory.
       */
      destination: string
      /**
       * The digest the recipe installed.
       */
      digest: string
      type: 'remove_file'
    }
  | {
      /**
       * The configuration file under the application's documented directory.
       */
      file: string
      /**
       * The key path, as dotted members.
       */
      key: string
      type: 'remove_configuration_key'
    }
/**
 * The stable identifier of one control.
 */
export type ControlId = string
/**
 * The stable identifier of one document node.
 */
export type NodeId = string
/**
 * The state of the binding a control belongs to.
 */
export type BindingState =
  'bound' | 'upstream_busy' | 'awaiting_person' | 'disabled' | 'native_only_volatile'
/**
 * How the broker reaches the upstream.
 *
 * The broker owns the handle. A connector names the kind and its bounded parameters; the
 * executable, launch, upstream identity and environment come from the binding the host made, so
 * a package cannot substitute an arbitrary URL, process or path.
 */
export type BrokerTransport =
  'stdio' | 'private_socket' | 'loopback_http' | 'web_socket' | 'server_sent_events' | 'byte_stream'
/**
 * What a host currently knows about one capability on one subject.
 *
 * Runtime states distinguish the reasons something does not work, because "unavailable" alone
 * sends a person to the wrong fix.
 */
export type CapabilityState =
  | 'qualified_available'
  | 'version_qualified'
  | 'missing_installation'
  | 'permission_required'
  | 'incompatible'
  | 'temporarily_unavailable'
  | 'not_tested'
/**
 * What an action does. The broker validates the prepared effect against this class.
 */
export type EffectClass =
  | 'observe'
  | 'upstream.prompt'
  | 'upstream.cancel'
  | 'upstream.attachment'
  | 'approval.decode'
  | 'approval.respond'
  | 'terminal.input'
/**
 * Where a capability record came from.
 */
export type EvidenceSource = 'host_probe' | 'live_binding' | 'signed_record' | 'package_declaration'
/**
 * A stable code for one kind of finding.
 *
 * Codes are part of the contract: a publisher's build, a catalogue pipeline and a host all
 * report the same code for the same defect, so a fixture can assert on it and a person can look
 * it up.
 */
export type FindingCode =
  | 'directory_unreadable'
  | 'manifest_missing'
  | 'manifest_unreadable'
  | 'manifest_version_unsupported'
  | 'unsafe_path'
  | 'not_a_regular_file'
  | 'case_colliding_path'
  | 'duplicate_path'
  | 'undeclared_file'
  | 'missing_payload'
  | 'size_mismatch'
  | 'digest_mismatch'
  | 'package_too_large'
  | 'too_many_files'
  | 'unbounded_version_range'
  | 'version_range_excludes_host'
  | 'no_match_rules'
  | 'no_platforms'
  | 'duplicate_action_id'
  | 'action_not_registered'
  | 'effect_without_capability'
  | 'duplicate_capability'
  | 'bridge_without_capability'
  | 'attachment_without_capability'
  | 'predicate_invalid'
  | 'parameter_schema_invalid'
  | 'document_too_large'
  | 'voice_projection_unknown'
  | 'connector_table_invalid'
  | 'connector_method_unrouted'
  | 'connector_payload_missing'
  | 'connector_undeclared'
  | 'connector_plugin_mismatch'
  | 'unknown_effect_class'
  | 'unknown_capability'
  | 'name_not_utf8'
  | 'duplicate_member'
  | 'payload_role_invalid'
  | 'implementation_mismatch'
  | 'implementation_unsatisfied'
  | 'bridge_recipe_invalid'
  | 'duplicate_element_id'
  | 'control_parameters_widen'
  | 'qualification_invalid'
  | 'integration_without_capability'
  | 'integration_invalid'
  | 'launch_probe_without_capability'
  | 'launch_probe_invalid'
  | 'acp_launch_without_capability'
  | 'acp_launch_invalid'
/**
 * How messages are separated on the wire.
 */
export type Framing =
  | {
      /**
       * Maximum bytes in one line.
       */
      max_message_bytes: string
      type: 'line_delimited_json'
    }
  | {
      /**
       * The header that carries the length.
       */
      length_header: string
      /**
       * Maximum bytes in one body.
       */
      max_message_bytes: string
      type: 'content_length'
    }
  | {
      /**
       * Maximum bytes in one body.
       */
      max_message_bytes: string
      /**
       * Width of the length prefix in bytes.
       */
      prefix_bytes: number
      type: 'length_prefixed'
    }
  | {
      /**
       * Maximum bytes in one event.
       */
      max_message_bytes: string
      type: 'server_sent_events'
    }
/**
 * What a native method does to the upstream.
 */
export type MethodClass = 'observation' | 'mutation' | 'credential' | 'unsupported'
/**
 * A relative POSIX path inside the package, in ASCII letters, digits, '.', '-' and '_'. At most 8 segments. A '..' or '.' segment, a segment of only dots, a trailing dot, a Windows device name, a case-folded collision with another path and a path that shadows another's directory are all rejected by the host; a pattern cannot express them.
 */
export type PackagePath = string
/**
 * What one payload in a package is.
 */
export type PayloadRole =
  'connector' | 'presentation' | 'component' | 'asset' | 'native_bridge' | 'skill' | 'fixture'
/**
 * One capability a package may request. The vocabulary is closed.
 */
export type PluginCapability =
  | 'metadata.match'
  | 'presentation.declarative'
  | 'broker.semantic_events'
  | 'terminal.stream'
  | 'terminal.transcript_tail'
  | 'terminal.input'
  | 'filesystem.read'
  | 'network.outbound'
  | 'process.observe'
  | 'upstream.action'
  | 'approval.decode'
  | 'approval.respond'
  | 'native_bridge.install'
  | 'command_integration.launch'
  | 'launch.probe'
/**
 * A fact about the current presentation that a control can depend on.
 */
export type PresentationFlag =
  | 'pending_approval'
  | 'draft_not_empty'
  | 'compact_layout'
  | 'transfer_in_progress'
  | 'holds_input_lease'
/**
 * Why a package stops receiving new bindings.
 */
export type RevocationReason = 'withdrawn' | 'vulnerable' | 'key_compromise' | 'superseded'
/**
 * How prominently a client presents a control.
 *
 * Priority is semantic, not visual: it says how important the action is, and each client decides
 * what that looks like on its own platform.
 */
export type SemanticPriority = 'primary' | 'secondary' | 'overflow' | 'destructive'
/**
 * An icon from the standard set every client ships.
 */
export type StandardIcon =
  | 'play'
  | 'stop'
  | 'pause'
  | 'check'
  | 'cross'
  | 'retry'
  | 'open'
  | 'copy'
  | 'attachment'
  | 'file'
  | 'folder'
  | 'diff'
  | 'terminal'
  | 'tool'
  | 'warning'
  | 'info'
  | 'error'
  | 'settings'
  | 'search'
  | 'person'
  | 'question'
  | 'send'

/**
 * Generated from the Rust types in crates/kr-plugin-sdk. Rust is canonical: edit the Rust types and regenerate. Every property below names one root document; $defs holds the referenced types.
 */
export interface KalaReachPluginSDK {
  action_invocation?: ActionInvocation
  capability_evidence?: CapabilityEvidence
  catalogue_index?: CatalogueIndex
  connector_manifest?: ConnectorManifest
  document_node?: DocumentNode
  index_entry?: IndexEntry
  instance_limits?: InstanceLimits
  plugin_identity?: PluginIdentity
  plugin_manifest?: PluginManifest
  presentation_manifest?: PresentationManifest
  publisher_record?: PublisherRecord
  repository_budgets?: RepositoryBudgets
  unsupported_node?: UnsupportedNode
  validation_report?: Report
  visibility_predicate?: Predicate
  /**
   * Every closed vocabulary in the package contract. This is a vocabulary rather than a document: it exists so each enumeration has one named type.
   */
  vocabulary?: {
    architecture?: Architecture
    binding_state?: BindingState
    broker_transport?: BrokerTransport
    capability_state?: CapabilityState
    effect_class?: EffectClass
    evidence_source?: EvidenceSource
    finding_code?: FindingCode
    framing?: Framing
    invalidation_trigger?: InvalidationTrigger
    method_class?: MethodClass
    operating_system?: OperatingSystem
    package_path?: PackagePath
    package_version?: PackageVersion
    payload_digest?: PayloadDigest
    payload_role?: PayloadRole
    plugin_capability?: PluginCapability
    presentation_flag?: PresentationFlag
    revocation_reason?: RevocationReason
    semantic_priority?: SemanticPriority
    standard_icon?: StandardIcon
    version_range?: VersionRange
  }
}
/**
 * An action invocation the host has not yet checked.
 *
 * The host rechecks the effect class, the parameters and the grant on every invocation, so a
 * control that was visible when it was rendered cannot dispatch after the state it depended on
 * changed.
 */
export interface ActionInvocation {
  /**
   * The action being invoked.
   */
  action_id: string
  /**
   * The supplied parameter values, keyed by parameter name.
   */
  arguments: ActionArgument[]
  /**
   * The pending resource this invocation answers.
   *
   * Present exactly when the action's effect class is [`EffectClass::ApprovalRespond`]. The
   * upstream's own request identifier is not here: an answer carries the identifier the named
   * resource recorded, so it resolves only the request it names.
   */
  resource_id: PendingResourceId | null
}
/**
 * One supplied parameter value.
 */
export interface ActionArgument {
  /**
   * The parameter name.
   */
  name: string
  /**
   * The supplied value.
   */
  value:
    | {
        /**
         * The text.
         */
        text: string
        type: 'text'
      }
    | {
        type: 'integer'
        /**
         * The number.
         */
        value: number
      }
    | {
        type: 'boolean'
        /**
         * The decision.
         */
        value: boolean
      }
    | {
        /**
         * The chosen identifier.
         */
        choice_id: string
        type: 'choice'
      }
    | {
        /**
         * The opaque handle.
         */
        handle: string
        type: 'attachment_handle'
      }
    | {
        /**
         * The node identifier.
         */
        node_id: string
        type: 'node_ref'
      }
}
/**
 * One capability evidence record.
 */
export interface CapabilityEvidence {
  /**
   * The versioned capability this record is about.
   */
  capability_id: string
  /**
   * The capability version.
   */
  capability_version: string
  /**
   * The user-facing reason, required whenever the state is not usable.
   */
  disabled_reason: DisabledReason | null
  identity: SubjectIdentity
  /**
   * What makes it stale.
   */
  invalidated_by: InvalidationTrigger[]
  /**
   * When the record was gathered.
   */
  observed_at: string
  /**
   * Current evidence for a versioned capability. Never permission.
   */
  revision: string
  /**
   * Where the record came from.
   */
  source: 'host_probe' | 'live_binding' | 'signed_record' | 'package_declaration'
  /**
   * The current state.
   */
  state:
    | 'qualified_available'
    | 'version_qualified'
    | 'missing_installation'
    | 'permission_required'
    | 'incompatible'
    | 'temporarily_unavailable'
    | 'not_tested'
  subject: EvidenceSubject
}
/**
 * The exact identity the evidence was gathered against.
 */
export interface SubjectIdentity {
  /**
   * The digest of the tested binary, where the subject is a binary.
   */
  binary_digest: PayloadDigest | null
  /**
   * The binding the evidence was gathered through, where a live binding gathered it.
   *
   * An installed upgrade does not invalidate an old running process's correctly pinned
   * identity, which is only expressible if the record names the binding rather than the
   * package.
   */
  binding_revision: CapabilityRevision | null
  /**
   * The digest of that package's manifest.
   */
  package_digest: PayloadDigest | null
  /**
   * The package the evidence is about, where it is about one.
   */
  plugin_id: PluginId | null
  /**
   * The digest of the signed qualification profile the evidence came from, where one did.
   */
  profile_digest: PayloadDigest | null
  /**
   * The publisher whose signed record supplied the evidence, where one did.
   */
  publisher_id: PublisherId | null
  /**
   * The version of the tested schema or protocol, where the subject is one.
   */
  schema_version: PackageVersion | null
}
/**
 * What the record is about.
 */
export interface EvidenceSubject {
  /**
   * The application the evidence is about, where it is about one.
   */
  application: Label | null
  /**
   * The desktop session generation the evidence is bound to, where it is bound to one.
   */
  desktop_generation: Label | null
  /**
   * The environment the evidence was gathered in.
   */
  environment_id: string
  /**
   * The terminal profile the evidence is about, where it is about one.
   */
  terminal: Label | null
}
/**
 * The complete signed metadata snapshot.
 */
export interface CatalogueIndex {
  /**
   * The entries, ordered by publisher, plugin name and version.
   */
  entries: IndexEntry[]
  /**
   * The generation this snapshot is.
   *
   * A generation is what a host pins. Index activation is atomic after metadata verification,
   * so a host is always on one whole generation and never on a mixture of two.
   */
  generation: string
  /**
   * The index format version.
   */
  index_version: number
  /**
   * When the snapshot was built.
   */
  produced_at: string
  /**
   * The publishers whose packages appear in it.
   */
  publishers: PublisherRecord[]
}
/**
 * One entry in the catalogue index.
 */
export interface IndexEntry {
  /**
   * The executable builds of the application this release is qualified against, each with the
   * digest of its executable and the version it is.
   *
   * Absent from the document when there are none, so every index written before the member
   * existed reads, verifies and is written again exactly as it was: none has to be signed again.
   */
  builds?: QualifiedBuild[]
  /**
   * What it asks to be permitted.
   */
  capabilities: CapabilityRequest[]
  /**
   * The one-line description offline search reads.
   */
  description: string
  /**
   * A short display name. One line, no control or bidirectional characters.
   */
  display_name: string
  /**
   * Whether the package ships a Wasm component.
   */
  has_component: boolean
  /**
   * A SHA-256 digest as 64 lower-case hexadecimal characters.
   */
  manifest_digest: string
  /**
   * The exact length of the manifest.
   *
   * The manifest does not declare itself, so its length is here. A host checks a declared size
   * before it downloads, and the manifest is the first thing it downloads.
   */
  manifest_size_bytes: string
  /**
   * The applications the package recognises.
   */
  match_rules: MatchRule[]
  /**
   * Every payload, by hash and exact size.
   */
  payloads: PayloadRef[]
  /**
   * The platforms it supports.
   */
  platforms: PlatformSupport[]
  /**
   * A plugin identifier from its manifest.
   */
  plugin_id: string
  /**
   * The plugin name under that publisher.
   */
  plugin_name: string
  /**
   * The publisher that signs and maintains a package. Immutable for the package's life.
   */
  publisher_id: string
  /**
   * What the publisher qualified this release against.
   */
  qualification: QualificationResult[]
  /**
   * The revocation record, where this release has one.
   */
  revocation: RevocationRecord | null
  /**
   * A semantic version range, such as '>=0.1, <0.2'. An unbounded range is rejected.
   */
  sdk_range: string
  source: SourcePin
  /**
   * The sum of every payload size and the manifest's own length.
   */
  total_size_bytes: string
  /**
   * An exact semantic version, such as 1.4.0 or 2.0.0-rc.1.
   */
  version: string
  /**
   * A semantic version range, such as '>=0.1, <0.2'. An unbounded range is rejected.
   */
  wit_range: string
}
/**
 * One executable build of the application a release is qualified against, as the signed index
 * names it: which application it is, where it was distributed from, the upstream version it is,
 * the platform it runs on, and the digest of the executable itself.
 *
 * It is signed with the index and kept apart from the package's bytes, so a generation can add or
 * withdraw a build for a release without a new package. A host takes an executable's version from
 * here and nowhere else: a record that names the digest of the exact bytes says what those bytes
 * are. Like a qualification result, it is not permission, and a later record cannot change the
 * version a live binding was bound with.
 */
export interface QualifiedBuild {
  /**
   * A short display name. One line, no control or bidirectional characters.
   */
  application: string
  /**
   * The architecture it runs on.
   */
  architecture: 'x86_64' | 'aarch64'
  /**
   * A short display name. One line, no control or bidirectional characters.
   */
  distribution: string
  /**
   * A SHA-256 digest as 64 lower-case hexadecimal characters.
   */
  executable_digest: string
  /**
   * An operating system a package supports.
   */
  os: 'linux' | 'mac_os' | 'windows'
  /**
   * An exact semantic version, such as 1.4.0 or 2.0.0-rc.1.
   */
  version: string
}
/**
 * A capability a package asks for, with the reason a reviewer and a user read.
 */
export interface CapabilityRequest {
  /**
   * The requested capability.
   */
  capability:
    | 'metadata.match'
    | 'presentation.declarative'
    | 'broker.semantic_events'
    | 'terminal.stream'
    | 'terminal.transcript_tail'
    | 'terminal.input'
    | 'filesystem.read'
    | 'network.outbound'
    | 'process.observe'
    | 'upstream.action'
    | 'approval.decode'
    | 'approval.respond'
    | 'native_bridge.install'
    | 'command_integration.launch'
    | 'launch.probe'
  /**
   * Why the package needs it. Shown in the installation grant.
   */
  reason: string
}
/**
 * One declarative match rule.
 */
export interface MatchRule {
  /**
   * How certain the rule is.
   */
  confidence: 'exact' | 'inferred'
  /**
   * The distribution the application was installed from, where the rule names one.
   */
  distribution: DistributionMatch | null
  executable: ExecutableMatch
  /**
   * The rule identifier, unique inside the package.
   */
  id: string
}
/**
 * How the executable is recognised.
 */
export interface ExecutableMatch {
  /**
   * The executable's file stem.
   */
  file_stem: string
  /**
   * Whole path segments the executable's directory must end with.
   */
  path_suffix: string[]
  /**
   * The versions the rule covers, where the host can read a version.
   */
  version_range: VersionRange | null
}
/**
 * One payload, named by its path, its digest and its exact length.
 *
 * The declared size is checked before download and the actual size and digest during processing,
 * so a payload cannot expand past what the manifest declared.
 *
 * `plugin.json` is not listed here. It is the document doing the declaring, so its own digest
 * belongs in the catalogue index entry that points at it, not inside itself.
 */
export interface PayloadRef {
  /**
   * A SHA-256 digest as 64 lower-case hexadecimal characters.
   */
  digest: string
  /**
   * Where it lives in the package.
   */
  path: string
  /**
   * What the payload is.
   */
  role: 'connector' | 'presentation' | 'component' | 'asset' | 'native_bridge' | 'skill' | 'fixture'
  /**
   * Its exact length in bytes.
   */
  size_bytes: string
}
/**
 * One operating system and the architectures a package supports on it.
 */
export interface PlatformSupport {
  /**
   * The architectures supported on it.
   */
  architectures: Architecture[]
  /**
   * An operating system a package supports.
   */
  os: 'linux' | 'mac_os' | 'windows'
}
/**
 * One compatibility result the catalogue carries about a package.
 *
 * Section 25 stores compatibility results beside the manifests and hashes. Section 11 ships that
 * qualification data as signed, immutable catalogue artefacts, separately from host binaries, so
 * updating it cannot create new primitive effects, raise a grant or turn an old live binding into
 * a different version.
 *
 * A result says how a version behaved where it was tested. It is not permission, and it is not a
 * live binding: a host still probes, still checks its grant and still rechecks the capability
 * revision on every action.
 */
export interface QualificationResult {
  /**
   * The versioned capability the result is about.
   */
  capability_id: string
  /**
   * An exact semantic version, such as 1.4.0 or 2.0.0-rc.1.
   */
  capability_version: string
  /**
   * A SHA-256 digest as 64 lower-case hexadecimal characters.
   */
  profile_digest: string
  /**
   * Where the result came from.
   */
  source: 'host_probe' | 'live_binding' | 'signed_record' | 'package_declaration'
  /**
   * What the result is.
   *
   * A catalogue result can report that a version was qualified or that it is incompatible. It
   * cannot report that a capability is available on a host it has never seen.
   */
  state:
    | 'qualified_available'
    | 'version_qualified'
    | 'missing_installation'
    | 'permission_required'
    | 'incompatible'
    | 'temporarily_unavailable'
    | 'not_tested'
  /**
   * What a person reads about it.
   */
  statement: string
  /**
   * A short display name. One line, no control or bidirectional characters.
   */
  subject: string
}
/**
 * A revocation record.
 *
 * A revoked package stops new bindings. An active binding receives a warning and follows the
 * administrator's explicit disable policy; it does not change under a live request.
 */
export interface RevocationRecord {
  /**
   * Why it was revoked.
   */
  reason: 'withdrawn' | 'vulnerable' | 'key_compromise' | 'superseded'
  /**
   * When the revocation was published.
   */
  revoked_at: string
  /**
   * What a person reads about it.
   */
  statement: string
}
/**
 * Where the source came from.
 */
export interface SourcePin {
  /**
   * Where the source lives.
   */
  repository: string
  /**
   * The exact revision the package was built from.
   */
  revision: string
}
/**
 * A publisher record.
 *
 * Publishers are named in the index so a person can see who signed a package before installing
 * it, and so a delegation can be scoped to one publisher's path.
 */
export interface PublisherRecord {
  /**
   * A short display name. One line, no control or bidirectional characters.
   */
  display_name: string
  /**
   * Whether this publisher ships with KalaReach.
   */
  first_party: boolean
  /**
   * Where the publisher's own source and contact details live.
   */
  homepage: string
  /**
   * The publisher that signs and maintains a package. Immutable for the package's life.
   */
  id: string
}
/**
 * The connector manifest.
 */
export interface ConnectorManifest {
  /**
   * What the table pins about the package's agent when the host starts it in ACP mode: the
   * protocol version it is qualified for, its dialect, the tool kinds a person may allow once
   * and the prompt prefixes that are refused.
   *
   * A table that does not state it leaves the member out, and the host starts no agent of the
   * package in ACP mode from it. A package that states it declares an `sdk_range` written in
   * release versions only that admits no SDK version before the one the contract's `arrivals`
   * table lists for this member.
   */
  acp?: AcpMember | null
  /**
   * Where an answer to a pending approval goes, for a table that answers approvals.
   *
   * Null for a table that answers none. Without a destination nothing a package declares can
   * answer an approval on this connection, whatever trust it is granted.
   */
  decision_destination: DecisionDestination | null
  /**
   * How an application server reads the answer to an approval it asked, for a table of one.
   *
   * A table that does not leaves the member out, so a connector written before the member
   * existed reads and hashes exactly as it did. It is the other way a table answers
   * approvals, and a table declares one way.
   */
  decision_response?: DecisionResponse | null
  /**
   * How messages are separated.
   */
  framing:
    | {
        /**
         * Maximum bytes in one line.
         */
        max_message_bytes: string
        type: 'line_delimited_json'
      }
    | {
        /**
         * The header that carries the length.
         */
        length_header: string
        /**
         * Maximum bytes in one body.
         */
        max_message_bytes: string
        type: 'content_length'
      }
    | {
        /**
         * Maximum bytes in one body.
         */
        max_message_bytes: string
        /**
         * Width of the length prefix in bytes.
         */
        prefix_bytes: number
        type: 'length_prefixed'
      }
    | {
        /**
         * Maximum bytes in one event.
         */
        max_message_bytes: string
        type: 'server_sent_events'
      }
  /**
   * How the forwarder reads the hook payload of the application's bridge: where the event and
   * the session are, which event names report which of six things, and where the members a
   * report carries are.
   *
   * A table that does not state it leaves the member out, and a bridge's forwarder then reads the
   * payload as Claude Code writes it, so a connector written before the member existed reads and
   * hashes exactly as it did. A package that states it declares an `sdk_range` from SDK 0.1.8.
   */
  hook_events?: HookEvents | null
  /**
   * The environment variables the package's command integration sets, each by exact name and
   * value with the reason a reviewer reads, under the rules the package contract publishes as
   * `command_integration.launch_variable_rules`.
   *
   * A table that does not state it leaves the member out, so a connector written before the
   * member existed reads and hashes exactly as it did; its integration may then set a pair of
   * the contract's `command_integration.permitted_variables` without declaring it, only where
   * its `sdk_range` is written in release versions only and admits an SDK version before the
   * member arrived. A package that states it declares an `sdk_range` written in release
   * versions only that admits no SDK version before the one the contract's `arrivals` table
   * lists for this member, and the statement the owner confirms says that every program the
   * command starts gets the variables too, unless the command removes them.
   */
  launch_variables?: LaunchVariable[] | null
  /**
   * The manifest format version.
   */
  manifest_version: number
  /**
   * The members a message is read by beyond its identifier and method, for a table of an
   * application server a native terminal speaks to.
   *
   * A table for a server that its package's command integration declares states them. A table
   * that does not leaves the member out, so a connector written before the member existed
   * reads and hashes exactly as it did.
   */
  messages?: MessageMembers | null
  method_path: FieldPath7
  /**
   * What each method does.
   */
  methods: MethodClassification[]
  /**
   * What the host reads out of the backend's stream to know the terminal's conversation and
   * turn, for a table of an application server a native terminal speaks to.
   *
   * A table that does not leaves the member out, and the host then reads no thread from the
   * stream.
   */
  observation?: Observation | null
  /**
   * How the application's protocol spells the core's own operations, for a table of an
   * application server a native terminal speaks to.
   *
   * A table that does not leaves the member out, and the host sends no prompt, steer or
   * cancellation of its own to the application.
   */
  operations?: Operations | null
  /**
   * Where the files of the package's native bridge are placed under the account's home, and the
   * closed shape of each: the application's directory, the folder in it that holds one folder
   * for each plugin, and the files each holds.
   *
   * A table that does not state it leaves the member out, and the host places the bridge by the
   * layout it holds for the application's label, so a connector written before the member
   * existed reads and hashes exactly as it did. A package that states it declares an
   * `sdk_range` from SDK 0.1.9, and the installation statement the owner confirms says what the
   * host checks of the files and what it does not.
   */
  placement?: Placement | null
  /**
   * A plugin identifier from its manifest.
   */
  plugin_id: string
  protocol: ProtocolPin
  /**
   * What the publisher says about the qualification behind this table.
   */
  qualification_note: Summary | null
  request_id_path: FieldPath18
  /**
   * How a response is matched to its request.
   */
  response_correlation:
    | {
        id_path: FieldPath19
        type: 'matching_id'
      }
    | {
        type: 'ordered'
      }
  /**
   * The routes.
   */
  routes: Route[]
  /**
   * The commands the package's agent takes at its own terminal, each a name and a summary,
   * for the build the table is qualified for.
   *
   * The list describes commands. It registers no operation and grants nothing, and no host
   * writes a command to a terminal from it. A table that does not state it leaves the member
   * out and declares no commands, so a connector written before the member existed reads and
   * hashes exactly as it did. The member arrived at SDK 0.1.14: a package that states it
   * declares an `sdk_range` written in release versions only that admits no SDK version
   * before the one the contract's `arrivals` table lists for it. A member that lists no
   * command is refused: a table that declares none leaves it out.
   */
  terminal_commands?: TerminalCommand[] | null
  /**
   * How the broker reaches the upstream.
   */
  transport:
    | 'stdio'
    | 'private_socket'
    | 'loopback_http'
    | 'web_socket'
    | 'server_sent_events'
    | 'byte_stream'
  /**
   * Whether the connector has a tested volatile forwarding mode.
   *
   * Without one it is not a resilient managed gateway, so this host serves no gateway for it:
   * a launch of its application runs as typed, and its unchanged terminal integration is the
   * supported path on receipt-storage failure. The manifest says so rather than letting a
   * reader assume otherwise.
   */
  volatile_forwarding: boolean
}
/**
 * What a table pins about one agent that speaks ACP.
 */
export interface AcpMember {
  /**
   * The kinds of tool call a person may allow once. A request of any other kind can only be
   * declined.
   */
  allowed_kinds: AcpToolKind[]
  /**
   * How the agent behaves where the protocol leaves it open.
   */
  dialect: 'gemini' | 'qoder'
  /**
   * The protocol version the agent is qualified for. The host's client speaks
   * [`PROTOCOL_VERSION`] only.
   */
  protocol_version: number
  /**
   * The characters a prompt may not start with, after the white space and invisible
   * characters at its start are removed. `/` and `$` are always listed.
   */
  text_prefixes: string[]
}
/**
 * Where an answer to a pending approval goes, and what the upstream reads for each decision.
 *
 * The broker answers a pending request by sending one routed method. This says which method,
 * which requests it answers, where the answer repeats the identifier of the request it answers,
 * where the decision goes, and the exact value the upstream reads for each decision a person can
 * make. The identifier comes from the pending request and the value from this mapping, so an
 * answer carries nothing a caller typed: a decision the mapping does not list is refused rather
 * than sent, and an answer cannot name a request other than the one it resolves.
 */
export interface DecisionDestination {
  /**
   * The routed method whose requests this destination answers.
   *
   * The upstream sends it; a message of this method is a pending approval. The table
   * otherwise could not say which of the messages it routes asks for a decision.
   */
  answers: string
  decision_path: FieldPath
  /**
   * Every decision a person can make, and the value the upstream reads for it.
   */
  decisions: DecisionValue[]
  /**
   * The routed method that carries the answer.
   */
  method: string
  request_id_path: FieldPath1
}
/**
 * Where the answer carries the decision.
 */
export interface FieldPath {
  /**
   * The path segments, from the root of the message.
   */
  segments: FieldSegment[]
}
/**
 * One decision and the upstream's own value for it.
 */
export interface DecisionValue {
  /**
   * The decision, as a validated answer names it.
   */
  decision: string
  /**
   * The value written at the decision path, exactly as the upstream reads it.
   */
  value: string
}
/**
 * Where the answer carries the identifier of the request it answers.
 *
 * An answer is a response to that request, so this is where the table matches a response to
 * its request: the path of its [`ResponseCorrelation::MatchingId`].
 */
export interface FieldPath1 {
  /**
   * The path segments, from the root of the message.
   */
  segments: FieldSegment[]
}
/**
 * Where an answer goes when the application reads it as the response to the request it asked.
 *
 * An application server that asks its client for a decision reads the answer as the response to
 * that very request: the response repeats the request's identifier, and one member of its result
 * carries the decision. This says which requests are decisions, which member of the result
 * carries the answer, and the value the application reads for each decision a person can make.
 * The identifier comes from the pending request and the value from this mapping, so an answer
 * carries nothing a caller typed. A table answers one way: through a [`DecisionDestination`] or
 * through this, never both.
 */
export interface DecisionResponse {
  /**
   * The routed methods whose requests ask for a decision.
   *
   * The application sends them; a message of one of these methods is a pending approval.
   */
  answers: MethodName[]
  /**
   * Every decision a person can make, and the value the application reads for it.
   */
  decisions: DecisionValue[]
  /**
   * The member of the response's result that carries the decision.
   */
  result_member: string
}
/**
 * What a hook's payload means, for one application.
 */
export interface HookEvents {
  /**
   * How the application names the contact skill's tool, for a package that reports it.
   */
  contact?: HookContact | null
  details?: HookDetails
  event: FieldPath5
  /**
   * The event names the forwarder reports, one to thirty-two, each with what it reports. An
   * event not named here is answered and reports nothing.
   */
  events: HookEvent[]
  thread: FieldPath6
}
/**
 * How the application names the contact skill's tool and the request it asked.
 */
export interface HookContact {
  /**
   * The other members the application names the server or the tool by. When the payload holds
   * one of them, it has to agree with the contact skill's own name.
   */
  agreeing?: HookAgreement[]
  tool_input: FieldPath3
  /**
   * How the application spells the tool's name at the `tool_name` place: plain characters and
   * the words `{server}` and `{tool}`, which the host expands to the contact skill's server
   * name and tool name before it compares for equality.
   */
  tool_name: string
}
/**
 * A member that names the contact skill's server or tool, and which one.
 */
export interface HookAgreement {
  /**
   * Which of the two it names.
   */
  names: 'server' | 'tool'
  place: FieldPath2
}
/**
 * Where the payload names it.
 */
export interface FieldPath2 {
  /**
   * The path segments, from the root of the message.
   */
  segments: FieldSegment[]
}
/**
 * Where the tool's input object is. The request identifier is its member `request_id`.
 */
export interface FieldPath3 {
  /**
   * The path segments, from the root of the message.
   */
  segments: FieldSegment[]
}
/**
 * The members a report carries.
 */
export interface HookDetails {
  /**
   * Why a session ended.
   */
  end_reason?: FieldPath4 | null
  /**
   * Which notification this is.
   */
  notification_kind?: FieldPath4 | null
  /**
   * The notification's text.
   */
  notification_text?: FieldPath4 | null
  /**
   * How a session started.
   */
  start_source?: FieldPath4 | null
  /**
   * The tool that ran.
   */
  tool_name?: FieldPath4 | null
}
/**
 * A bounded path into a decoded native message.
 *
 * The grammar is member names and array indices only, with no wildcard, no filter and no
 * recursive descent. The broker evaluates it against every framed message on the forwarding
 * path, so it must cost a fixed number of lookups.
 */
export interface FieldPath4 {
  /**
   * The path segments, from the root of the message.
   */
  segments: FieldSegment[]
}
/**
 * A bounded path into a decoded native message.
 *
 * The grammar is member names and array indices only, with no wildcard, no filter and no
 * recursive descent. The broker evaluates it against every framed message on the forwarding
 * path, so it must cost a fixed number of lookups.
 */
export interface FieldPath5 {
  /**
   * The path segments, from the root of the message.
   */
  segments: FieldSegment[]
}
/**
 * One event name and what it reports.
 */
export interface HookEvent {
  /**
   * The start source that makes this a continuation of the thread already selected, for a
   * session start.
   *
   * A start whose source reads as this one goes on in the same thread; every other start is a
   * new selection. It needs the `start_source` place.
   */
  continued_by?: string | null
  /**
   * The name the application gives the event.
   */
  name: string
  /**
   * What the forwarder reports for it.
   */
  report:
    | 'session_started'
    | 'session_ended'
    | 'tool_finished'
    | 'tool_failed'
    | 'notification'
    | 'turn_ended'
}
/**
 * A bounded path into a decoded native message.
 *
 * The grammar is member names and array indices only, with no wildcard, no filter and no
 * recursive descent. The broker evaluates it against every framed message on the forwarding
 * path, so it must cost a fixed number of lookups.
 */
export interface FieldPath6 {
  /**
   * The path segments, from the root of the message.
   */
  segments: FieldSegment[]
}
/**
 * One environment variable a package's command integration sets, with the reason a reviewer
 * reads.
 */
export interface LaunchVariable {
  /**
   * The variable's name.
   */
  name: string
  /**
   * Why the package needs the variable, in the package's own words. A reviewer reads it; the
   * owner's statement does not carry it.
   */
  reason: string
  /**
   * The value the integration sets it to.
   */
  value: string
}
/**
 * The top-level members a message is read by, beyond its identifier and its method.
 *
 * A table for the application server a native terminal speaks to names them here: the member a
 * request carries its parameters in, the member a successful response carries its result in, and
 * the member a failed response carries its error in. A host that runs such a server treats a
 * frame that names the method member as a request, a frame that names exactly one of the result
 * and error members as a response, and anything else as neither, so the three names and the
 * identifier and method members all differ.
 */
export interface MessageMembers {
  /**
   * The member a failed response carries its error in.
   */
  error: string
  /**
   * The member a request carries its parameters in.
   */
  params: string
  /**
   * The member a successful response carries its result in.
   */
  result: string
}
/**
 * A bounded path into a decoded native message.
 *
 * The grammar is member names and array indices only, with no wildcard, no filter and no
 * recursive descent. The broker evaluates it against every framed message on the forwarding
 * path, so it must cost a fixed number of lookups.
 */
export interface FieldPath7 {
  /**
   * The path segments, from the root of the message.
   */
  segments: FieldSegment[]
}
/**
 * One entry in the method classification table.
 */
export interface MethodClassification {
  /**
   * What it does.
   */
  class: 'observation' | 'mutation' | 'credential' | 'unsupported'
  /**
   * What the publisher qualified this classification against.
   */
  evidence: string
  /**
   * A native protocol method name in the connector's classification table.
   */
  method: string
}
/**
 * What the host reads out of a backend's stream to know which conversation and turn the
 * terminal is in.
 *
 * Nothing here lets a package say what happened: each route names a method the table routes and
 * the place in its message that names a thread, a turn or a request, and the host reads those
 * places itself. A conversation is never taken from matching prompt text and timestamps.
 */
export interface Observation {
  /**
   * The notification that reports a completed item with its whole text, which carries the
   * agent's own words.
   *
   * The member arrived at SDK 0.1.13: a package that states it declares an `sdk_range` from
   * that version. A table that does not state it gives no words, as before, and is written with
   * the same bytes. It is refused in a table that selects no thread or routes no turn start and
   * end, which binds no thread to read the words of.
   */
  agent_message?: AgentMessageRoute | null
  /**
   * The messages after which the terminal has no thread selected.
   */
  leaves?: LeaveRoute[]
  /**
   * The notification that a request of the application's was answered or cleared.
   */
  request_resolved?: ResolvedRoute | null
  /**
   * The terminal's requests whose success reply names the thread it selected.
   */
  selections?: SelectionRoute[]
  /**
   * The notification that a turn ended.
   */
  turn_ended?: TurnRoute | null
  /**
   * The notification that a turn started.
   */
  turn_started?: TurnRoute | null
}
/**
 * A notification that reports one completed item of the application's with its whole text, among
 * which are the agent's own words.
 *
 * Every place is in the notification's parameters. `when` picks the agent's message among the
 * kinds of item the method reports, by the conditions of a request that a table already has: the
 * method also reports a person's message, a command's output, a reasoning item and a tool's
 * result, and only an item that meets every condition is the agent's words. No text is joined from
 * parts: a table that routes only the parts of a message states no such route and gives no words.
 * The publisher of a qualified table is trusted to say which place holds the agent's words: a
 * signature shows where the table came from, not what a place means.
 */
export interface AgentMessageRoute {
  message: FieldPath8
  /**
   * The routed method, which travels from the application to the host.
   */
  method: string
  text: FieldPath9
  thread: FieldPath10
  /**
   * The conditions that make a reported item the agent's message. An empty list picks every
   * item the method reports.
   */
  when?: RequestCondition[]
}
/**
 * Where it names the application's own identifier for the item, from the root of the
 * message.
 */
export interface FieldPath8 {
  /**
   * The path segments, from the root of the message.
   */
  segments: FieldSegment[]
}
/**
 * Where it holds the item's whole text, from the root of the message.
 */
export interface FieldPath9 {
  /**
   * The path segments, from the root of the message.
   */
  segments: FieldSegment[]
}
/**
 * Where the notification names the thread the item belongs to, from the root of the message.
 */
export interface FieldPath10 {
  /**
   * The path segments, from the root of the message.
   */
  segments: FieldSegment[]
}
/**
 * A condition on a request: the place in its message must hold one of some scalar values.
 *
 * The place is a [`FieldPath`] from the root of the request's message. The condition is met when
 * the message has a value at that place and the value is equal to one of `values`; a message
 * with nothing at the place does not meet it, and neither does a condition that lists no value.
 */
export interface RequestCondition {
  place: FieldPath11
  /**
   * The values the place may hold; the condition is met when it holds any one of them.
   */
  values: ConditionValue[]
}
/**
 * Where the request's message holds the value, from the root of the message.
 */
export interface FieldPath11 {
  /**
   * The path segments, from the root of the message.
   */
  segments: FieldSegment[]
}
/**
 * A message after which the terminal no longer has a thread selected.
 *
 * It is a request the terminal sends or a notification the application sends; either way the
 * message names the thread it ends.
 */
export interface LeaveRoute {
  /**
   * A native protocol method name in the connector's classification table.
   */
  method: string
  thread: FieldPath12
}
/**
 * A bounded path into a decoded native message.
 *
 * The grammar is member names and array indices only, with no wildcard, no filter and no
 * recursive descent. The broker evaluates it against every framed message on the forwarding
 * path, so it must cost a fixed number of lookups.
 */
export interface FieldPath12 {
  /**
   * The path segments, from the root of the message.
   */
  segments: FieldSegment[]
}
/**
 * A notification that says a request of the application's was answered or cleared.
 */
export interface ResolvedRoute {
  /**
   * A native protocol method name in the connector's classification table.
   */
  method: string
  request_id: FieldPath13
}
/**
 * A bounded path into a decoded native message.
 *
 * The grammar is member names and array indices only, with no wildcard, no filter and no
 * recursive descent. The broker evaluates it against every framed message on the forwarding
 * path, so it must cost a fixed number of lookups.
 */
export interface FieldPath13 {
  /**
   * The path segments, from the root of the message.
   */
  segments: FieldSegment[]
}
/**
 * A request of the terminal whose success reply names the conversation it selected.
 */
export interface SelectionRoute {
  /**
   * The conditions under which the request starts a thread the terminal never shows.
   *
   * A request that meets every one of them starts a thread of the application's own, and the
   * terminal does not select it, so the host does not take the thread the reply names as the
   * one the terminal is in. An empty list is the earlier meaning: no request is hidden, and
   * every request this route matches selects the thread its reply names. The member is left
   * out of a table that states no conditions.
   */
  hidden_when?: RequestCondition[]
  /**
   * A native protocol method name in the connector's classification table.
   */
  method: string
  thread: FieldPath14
}
/**
 * A bounded path into a decoded native message.
 *
 * The grammar is member names and array indices only, with no wildcard, no filter and no
 * recursive descent. The broker evaluates it against every framed message on the forwarding
 * path, so it must cost a fixed number of lookups.
 */
export interface FieldPath14 {
  /**
   * The path segments, from the root of the message.
   */
  segments: FieldSegment[]
}
/**
 * A notification that says a turn started or ended in one thread.
 */
export interface TurnRoute {
  /**
   * A native protocol method name in the connector's classification table.
   */
  method: string
  thread: FieldPath15
  turn: FieldPath16
}
/**
 * A bounded path into a decoded native message.
 *
 * The grammar is member names and array indices only, with no wildcard, no filter and no
 * recursive descent. The broker evaluates it against every framed message on the forwarding
 * path, so it must cost a fixed number of lookups.
 */
export interface FieldPath15 {
  /**
   * The path segments, from the root of the message.
   */
  segments: FieldSegment[]
}
/**
 * A bounded path into a decoded native message.
 *
 * The grammar is member names and array indices only, with no wildcard, no filter and no
 * recursive descent. The broker evaluates it against every framed message on the forwarding
 * path, so it must cost a fixed number of lookups.
 */
export interface FieldPath16 {
  /**
   * The path segments, from the root of the message.
   */
  segments: FieldSegment[]
}
/**
 * The core's operations, as the application's protocol spells them.
 *
 * An operation the table does not declare is one the core does not send: the table is closed, and
 * a connector that declares none has the host send nothing of its own to the application.
 */
export interface Operations {
  /**
   * Queue a prompt behind the turn that is running.
   */
  prompt_queue?: OperationRoute | null
  /**
   * Submit a prompt now.
   */
  prompt_submit?: OperationRoute | null
  /**
   * Cancel the turn that is running.
   */
  turn_cancel?: OperationRoute | null
  /**
   * Steer the turn that is running.
   */
  turn_steer?: OperationRoute | null
}
/**
 * One of the core's operations as an application server writes it.
 *
 * The core writes a prompt, a steer and a cancellation itself, and this says how the application's
 * protocol spells each: the routed method, the request's parameters with a hole where the thread,
 * the turn or the text goes, and where the reply names the turn it started. Nothing else of what
 * the application reads can be said here, so a package cannot make the core send something it did
 * not qualify.
 *
 * A hole is a whole value, `{"$": "thread_id"}`, `{"$": "turn_id"}` or `{"$": "text"}`, and the
 * core fills it with a JSON string. Everything else in the template is written as it is. A hole
 * that names `attachment_path` is the one exception: it belongs to the item of an attachment route
 * and nowhere else.
 */
export interface OperationRoute {
  /**
   * Where the files a prompt carries go in the request, where the application takes them in
   * its prompt. Only a prompt submission can state it. An operation that states none is
   * written as before, and a prompt that carries files is refused by it.
   */
  attachments?: AttachmentRoute | null
  /**
   * A native protocol method name in the connector's classification table.
   */
  method: string
  /**
   * The request's parameters, with a hole where each value the core supplies goes.
   */
  params: {
    [k: string]: unknown
  }
  /**
   * Where the reply names the turn the operation started, from the root of the reply, where it
   * names one.
   */
  reply_turn?: FieldPath4 | null
}
/**
 * Where the files of a prompt go in the request, and what each one is written as.
 *
 * The core appends one value to the array named by `into` for each file the prompt carries, in
 * the order the person attached them, each value being `item` with its `attachment_path` hole
 * filled with the path of the file as the core's grant names it. Nothing else about a file
 * reaches the application: not its name, its type or its bytes. An array that already holds
 * values keeps them, and the files follow.
 */
export interface AttachmentRoute {
  into: FieldPath17
  /**
   * What one file is written as: an object that holds the hole `{"$": "attachment_path"}`
   * exactly once and no other hole. It is counted against the template's depth and size where
   * it lands, one level below the array.
   */
  item: {
    [k: string]: unknown
  }
}
/**
 * The array of the request's parameters the files are appended to, as member names from the
 * root of `params`. It has no index segment, and the array is one the operation's `params`
 * already holds, empty or not.
 */
export interface FieldPath17 {
  /**
   * The path segments, from the root of the message.
   */
  segments: FieldSegment[]
}
/**
 * Where a package says its native bridge is placed.
 */
export interface Placement {
  /**
   * The folder of the directory that holds one folder for each plugin: one plain component.
   */
  area: string
  /**
   * How the forwarder is written in a command of these files.
   */
  command_form: 'line' | 'argument_list'
  /**
   * The application's directory under the account's home, as plain components (one to three),
   * each of a directory that exists. The host makes none and follows no link in it, except the
   * first component of a compiled default that the package does not declare.
   */
  directory: string[]
  /**
   * The files each plugin's folder holds, one to eight, each tail named once.
   */
  files: PlacedFile[]
  /**
   * How the application keeps one plugin for each name, where it does.
   */
  one_per_name?: NameCheck | null
}
/**
 * One file of a placement.
 */
export interface PlacedFile {
  /**
   * What the file holds.
   */
  shape:
    | {
        kind: 'object'
        /**
         * The members that may be there.
         */
        members: ShapeMember[]
      }
    | {
        kind: 'map'
        values: Shape
      }
    | {
        items: Shape1
        kind: 'array'
      }
    | {
        kind: 'text'
        /**
         * The most bytes.
         */
        max_bytes: number
      }
    | {
        kind: 'boolean'
      }
    | {
        kind: 'number'
      }
    | {
        kind: 'exact'
        /**
         * The text.
         */
        value: string
      }
    | {
        kind: 'directory_name'
      }
    | {
        kind: 'record_path'
      }
    | {
        kind: 'command_handler'
      }
    | {
        kind: 'stdio_server'
      }
  /**
   * Its path in the plugin's folder, one to three plain components.
   */
  tail: string
}
/**
 * One member of an object shape.
 */
export interface ShapeMember {
  /**
   * Its name.
   */
  name: string
  /**
   * Whether the object has to hold it.
   */
  required?: boolean
  /**
   * What it is.
   */
  shape:
    | {
        kind: 'object'
        /**
         * The members that may be there.
         */
        members: ShapeMember[]
      }
    | {
        kind: 'map'
        values: Shape
      }
    | {
        items: Shape1
        kind: 'array'
      }
    | {
        kind: 'text'
        /**
         * The most bytes.
         */
        max_bytes: number
      }
    | {
        kind: 'boolean'
      }
    | {
        kind: 'number'
      }
    | {
        kind: 'exact'
        /**
         * The text.
         */
        value: string
      }
    | {
        kind: 'directory_name'
      }
    | {
        kind: 'record_path'
      }
    | {
        kind: 'command_handler'
      }
    | {
        kind: 'stdio_server'
      }
}
/**
 * How the application keeps one plugin for each name: the first it reads.
 */
export interface NameCheck {
  /**
   * The tail of the manifest that gives a plugin its name. Its shape has a required `name`
   * member of the kind `directory_name`.
   */
  manifest: string
  /**
   * Whether the application does not read a folder whose name starts with a dot as a plugin.
   */
  skips_hidden: boolean
}
/**
 * The upstream protocol this table is qualified against.
 */
export interface ProtocolPin {
  /**
   * The protocol name as the vendor publishes it.
   */
  name: string
  /**
   * A semantic version range, such as '>=0.1, <0.2'. An unbounded range is rejected.
   */
  qualified_range: string
  /**
   * An exact semantic version, such as 1.4.0 or 2.0.0-rc.1.
   */
  tested_version: string
}
/**
 * A bounded path into a decoded native message.
 *
 * The grammar is member names and array indices only, with no wildcard, no filter and no
 * recursive descent. The broker evaluates it against every framed message on the forwarding
 * path, so it must cost a fixed number of lookups.
 */
export interface FieldPath18 {
  /**
   * The path segments, from the root of the message.
   */
  segments: FieldSegment[]
}
/**
 * A bounded path into a decoded native message.
 *
 * The grammar is member names and array indices only, with no wildcard, no filter and no
 * recursive descent. The broker evaluates it against every framed message on the forwarding
 * path, so it must cost a fixed number of lookups.
 */
export interface FieldPath19 {
  /**
   * The path segments, from the root of the message.
   */
  segments: FieldSegment[]
}
/**
 * One route from a native method to the stream that carries it.
 */
export interface Route {
  /**
   * The direction the method travels.
   */
  direction: 'upstream_to_host' | 'host_to_upstream' | 'bidirectional'
  /**
   * A native protocol method name in the connector's classification table.
   */
  method: string
  /**
   * The method name exactly as it appears on the wire.
   */
  wire_name: string
}
/**
 * One command that an agent takes at its own terminal.
 */
export interface TerminalCommand {
  /**
   * The command's name, without its marker: one token of at most 64 characters, with no marker
   * (`/` or `$`), no white space and no control character.
   */
  name: string
  /**
   * The package summary. One line, no control or bidirectional characters.
   */
  summary: string
}
/**
 * One document node.
 */
export interface DocumentNode {
  /**
   * What the node is.
   */
  body:
    | {
        /**
         * A short display name. One line, no control or bidirectional characters.
         */
        author: string
        kind: 'message'
        /**
         * The package summary. One line, no control or bidirectional characters.
         */
        text: string
      }
    | {
        kind: 'markdown'
        /**
         * The Markdown source, rendered by the client's own renderer.
         */
        source: string
      }
    | {
        kind: 'tool'
        /**
         * A short display name. One line, no control or bidirectional characters.
         */
        name: string
        /**
         * Its outcome.
         */
        outcome: 'running' | 'succeeded' | 'failed' | 'cancelled'
        /**
         * The package summary. One line, no control or bidirectional characters.
         */
        summary: string
      }
    | {
        /**
         * The files.
         */
        files: DiffFile[]
        kind: 'diff'
      }
    | {
        kind: 'progress'
        /**
         * A short display name. One line, no control or bidirectional characters.
         */
        label: string
        /**
         * How far along it is.
         */
        state:
          | {
              /**
               * Completed units.
               */
              completed: string
              kind: 'determinate'
              /**
               * Total units.
               */
              total: string
            }
          | {
              kind: 'indeterminate'
            }
          | {
              kind: 'complete'
            }
          | {
              kind: 'failed'
            }
      }
    | {
        fields: ParameterSchema
        kind: 'form'
        submit: Control
        /**
         * A short display name. One line, no control or bidirectional characters.
         */
        title: string
      }
    | {
        /**
         * The attachment.
         */
        attachment_id: string
        kind: 'attachment'
        /**
         * A short display name. One line, no control or bidirectional characters.
         */
        name: string
        /**
         * Its size in bytes.
         */
        size_bytes: string
      }
    | {
        /**
         * The ledger resource.
         */
        approval_request_id: string
        kind: 'approval_ref'
      }
    | {
        kind: 'terminal_ref'
        /**
         * The session whose terminal this is.
         */
        session_id: string
      }
    | {
        control: Control1
        kind: 'action_button'
      }
    | {
        /**
         * The controls.
         */
        controls: Control2[]
        kind: 'action_group'
        /**
         * A short display name. One line, no control or bidirectional characters.
         */
        label: string
      }
    | {
        /**
         * The controls.
         */
        controls: Control2[]
        kind: 'command_palette'
      }
    | {
        contribute: Control3
        kind: 'attachment_entry'
        /**
         * A short display name. One line, no control or bidirectional characters.
         */
        label: string
      }
  /**
   * The stable identifier.
   */
  id: string
  /**
   * The revision of this node.
   */
  revision: string
}
/**
 * One entry in a diff node.
 */
export interface DiffFile {
  /**
   * Lines added.
   */
  added: number
  /**
   * The path as the upstream reported it.
   */
  path: string
  /**
   * Lines removed.
   */
  removed: number
}
/**
 * The fields.
 */
export interface ParameterSchema {
  /**
   * The parameters, in the order a client presents them.
   */
  parameters: ParameterDeclaration[]
}
/**
 * One parameter of an action.
 */
export interface ParameterDeclaration {
  /**
   * What it accepts.
   */
  kind:
    | {
        /**
         * Maximum length in characters.
         */
        max_length: number
        /**
         * Whether the client offers a multi-line field.
         */
        multiline: boolean
        type: 'text'
      }
    | {
        /**
         * Highest accepted value.
         */
        maximum: number
        /**
         * Lowest accepted value.
         */
        minimum: number
        type: 'integer'
      }
    | {
        type: 'boolean'
      }
    | {
        /**
         * The choices, each a stable identifier and its label.
         */
        choices: ParameterChoice[]
        type: 'choice'
      }
    | {
        type: 'attachment_handle'
      }
    | {
        type: 'node_ref'
      }
  /**
   * The label a person reads.
   */
  label: string
  /**
   * The parameter name.
   */
  name: string
  /**
   * Whether the action can be invoked without it.
   */
  required: boolean
}
/**
 * One choice in a [`ParameterKind::Choice`] parameter.
 */
export interface ParameterChoice {
  /**
   * The stable identifier submitted with the action.
   */
  id: string
  /**
   * The label a person reads.
   */
  label: string
}
/**
 * The control that submits the completed form.
 *
 * Submission is an action invocation like any other, so it carries a control rather than
 * a bare action name: the same label, icon, accessible description, priority, visibility
 * and disabled reason every other way of invoking an action carries.
 */
export interface Control {
  /**
   * The description a screen reader announces.
   */
  accessible_description: string
  /**
   * The registered action this control invokes.
   */
  action_id: string
  /**
   * The reason shown while the control is disabled.
   */
  disabled_reason: DisabledReason | null
  /**
   * When the control is present but not usable.
   */
  enabled_when:
    | {
        op: 'always'
      }
    | {
        op: 'never'
      }
    | {
        op: 'not'
        term: Predicate1
      }
    | {
        op: 'all'
        /**
         * The terms.
         */
        terms: Predicate[]
      }
    | {
        op: 'any'
        /**
         * The terms.
         */
        terms: Predicate[]
      }
    | {
        /**
         * The capability.
         */
        capability:
          | 'metadata.match'
          | 'presentation.declarative'
          | 'broker.semantic_events'
          | 'terminal.stream'
          | 'terminal.transcript_tail'
          | 'terminal.input'
          | 'filesystem.read'
          | 'network.outbound'
          | 'process.observe'
          | 'upstream.action'
          | 'approval.decode'
          | 'approval.respond'
          | 'native_bridge.install'
          | 'command_integration.launch'
          | 'launch.probe'
        op: 'capability'
        /**
         * The state it must be in.
         */
        state:
          | 'qualified_available'
          | 'version_qualified'
          | 'missing_installation'
          | 'permission_required'
          | 'incompatible'
          | 'temporarily_unavailable'
          | 'not_tested'
      }
    | {
        op: 'grant'
        /**
         * The right.
         */
        right:
          | 'session.view'
          | 'terminal.input'
          | 'terminal.geometry'
          | 'terminal.geometry.transfer'
          | 'terminal.palette'
          | 'agent.prompt'
          | 'agent.cancel'
          | 'agent.approval.respond'
          | 'question.respond'
          | 'files.read'
          | 'files.upload'
          | 'files.apply_diff'
          | 'project.create'
          | 'workspace.manage'
          | 'changeset.create'
          | 'session.create'
          | 'session.rename'
          | 'session.close'
          | 'session.share'
          | 'automation.manage'
          | 'host.manage'
          | 'voice.use'
      }
    | {
        op: 'binding'
        /**
         * The state.
         */
        state: 'bound' | 'upstream_busy' | 'awaiting_person' | 'disabled' | 'native_only_volatile'
      }
    | {
        /**
         * The node.
         */
        node_id: string
        op: 'node_present'
      }
    | {
        /**
         * The fact.
         */
        flag:
          | 'pending_approval'
          | 'draft_not_empty'
          | 'compact_layout'
          | 'transfer_in_progress'
          | 'holds_input_lease'
        op: 'flag'
      }
    | {
        op: 'pending_approval_for'
        /**
         * The upstream approval request.
         */
        request_id: string
      }
  /**
   * The standard icon.
   */
  icon:
    | 'play'
    | 'stop'
    | 'pause'
    | 'check'
    | 'cross'
    | 'retry'
    | 'open'
    | 'copy'
    | 'attachment'
    | 'file'
    | 'folder'
    | 'diff'
    | 'terminal'
    | 'tool'
    | 'warning'
    | 'info'
    | 'error'
    | 'settings'
    | 'search'
    | 'person'
    | 'question'
    | 'send'
  /**
   * The stable identifier.
   */
  id: string
  /**
   * A short display name. One line, no control or bidirectional characters.
   */
  label: string
  parameters: ParameterSchema1
  /**
   * How prominently a client presents it.
   */
  priority: 'primary' | 'secondary' | 'overflow' | 'destructive'
  /**
   * The revision of this control.
   */
  revision: string
  /**
   * One term of a visibility predicate.
   */
  visible_when:
    | {
        op: 'always'
      }
    | {
        op: 'never'
      }
    | {
        op: 'not'
        term: Predicate1
      }
    | {
        op: 'all'
        /**
         * The terms.
         */
        terms: Predicate[]
      }
    | {
        op: 'any'
        /**
         * The terms.
         */
        terms: Predicate[]
      }
    | {
        /**
         * The capability.
         */
        capability:
          | 'metadata.match'
          | 'presentation.declarative'
          | 'broker.semantic_events'
          | 'terminal.stream'
          | 'terminal.transcript_tail'
          | 'terminal.input'
          | 'filesystem.read'
          | 'network.outbound'
          | 'process.observe'
          | 'upstream.action'
          | 'approval.decode'
          | 'approval.respond'
          | 'native_bridge.install'
          | 'command_integration.launch'
          | 'launch.probe'
        op: 'capability'
        /**
         * The state it must be in.
         */
        state:
          | 'qualified_available'
          | 'version_qualified'
          | 'missing_installation'
          | 'permission_required'
          | 'incompatible'
          | 'temporarily_unavailable'
          | 'not_tested'
      }
    | {
        op: 'grant'
        /**
         * The right.
         */
        right:
          | 'session.view'
          | 'terminal.input'
          | 'terminal.geometry'
          | 'terminal.geometry.transfer'
          | 'terminal.palette'
          | 'agent.prompt'
          | 'agent.cancel'
          | 'agent.approval.respond'
          | 'question.respond'
          | 'files.read'
          | 'files.upload'
          | 'files.apply_diff'
          | 'project.create'
          | 'workspace.manage'
          | 'changeset.create'
          | 'session.create'
          | 'session.rename'
          | 'session.close'
          | 'session.share'
          | 'automation.manage'
          | 'host.manage'
          | 'voice.use'
      }
    | {
        op: 'binding'
        /**
         * The state.
         */
        state: 'bound' | 'upstream_busy' | 'awaiting_person' | 'disabled' | 'native_only_volatile'
      }
    | {
        /**
         * The node.
         */
        node_id: string
        op: 'node_present'
      }
    | {
        /**
         * The fact.
         */
        flag:
          | 'pending_approval'
          | 'draft_not_empty'
          | 'compact_layout'
          | 'transfer_in_progress'
          | 'holds_input_lease'
        op: 'flag'
      }
    | {
        op: 'pending_approval_for'
        /**
         * The upstream approval request.
         */
        request_id: string
      }
}
/**
 * The parameters this control supplies.
 *
 * A control may narrow its action's parameters but never widen them. The host checks the
 * invocation against the action's own schema regardless.
 */
export interface ParameterSchema1 {
  /**
   * The parameters, in the order a client presents them.
   */
  parameters: ParameterDeclaration[]
}
/**
 * The control.
 */
export interface Control1 {
  /**
   * The description a screen reader announces.
   */
  accessible_description: string
  /**
   * The registered action this control invokes.
   */
  action_id: string
  /**
   * The reason shown while the control is disabled.
   */
  disabled_reason: DisabledReason | null
  /**
   * When the control is present but not usable.
   */
  enabled_when:
    | {
        op: 'always'
      }
    | {
        op: 'never'
      }
    | {
        op: 'not'
        term: Predicate1
      }
    | {
        op: 'all'
        /**
         * The terms.
         */
        terms: Predicate[]
      }
    | {
        op: 'any'
        /**
         * The terms.
         */
        terms: Predicate[]
      }
    | {
        /**
         * The capability.
         */
        capability:
          | 'metadata.match'
          | 'presentation.declarative'
          | 'broker.semantic_events'
          | 'terminal.stream'
          | 'terminal.transcript_tail'
          | 'terminal.input'
          | 'filesystem.read'
          | 'network.outbound'
          | 'process.observe'
          | 'upstream.action'
          | 'approval.decode'
          | 'approval.respond'
          | 'native_bridge.install'
          | 'command_integration.launch'
          | 'launch.probe'
        op: 'capability'
        /**
         * The state it must be in.
         */
        state:
          | 'qualified_available'
          | 'version_qualified'
          | 'missing_installation'
          | 'permission_required'
          | 'incompatible'
          | 'temporarily_unavailable'
          | 'not_tested'
      }
    | {
        op: 'grant'
        /**
         * The right.
         */
        right:
          | 'session.view'
          | 'terminal.input'
          | 'terminal.geometry'
          | 'terminal.geometry.transfer'
          | 'terminal.palette'
          | 'agent.prompt'
          | 'agent.cancel'
          | 'agent.approval.respond'
          | 'question.respond'
          | 'files.read'
          | 'files.upload'
          | 'files.apply_diff'
          | 'project.create'
          | 'workspace.manage'
          | 'changeset.create'
          | 'session.create'
          | 'session.rename'
          | 'session.close'
          | 'session.share'
          | 'automation.manage'
          | 'host.manage'
          | 'voice.use'
      }
    | {
        op: 'binding'
        /**
         * The state.
         */
        state: 'bound' | 'upstream_busy' | 'awaiting_person' | 'disabled' | 'native_only_volatile'
      }
    | {
        /**
         * The node.
         */
        node_id: string
        op: 'node_present'
      }
    | {
        /**
         * The fact.
         */
        flag:
          | 'pending_approval'
          | 'draft_not_empty'
          | 'compact_layout'
          | 'transfer_in_progress'
          | 'holds_input_lease'
        op: 'flag'
      }
    | {
        op: 'pending_approval_for'
        /**
         * The upstream approval request.
         */
        request_id: string
      }
  /**
   * The standard icon.
   */
  icon:
    | 'play'
    | 'stop'
    | 'pause'
    | 'check'
    | 'cross'
    | 'retry'
    | 'open'
    | 'copy'
    | 'attachment'
    | 'file'
    | 'folder'
    | 'diff'
    | 'terminal'
    | 'tool'
    | 'warning'
    | 'info'
    | 'error'
    | 'settings'
    | 'search'
    | 'person'
    | 'question'
    | 'send'
  /**
   * The stable identifier.
   */
  id: string
  /**
   * A short display name. One line, no control or bidirectional characters.
   */
  label: string
  parameters: ParameterSchema1
  /**
   * How prominently a client presents it.
   */
  priority: 'primary' | 'secondary' | 'overflow' | 'destructive'
  /**
   * The revision of this control.
   */
  revision: string
  /**
   * One term of a visibility predicate.
   */
  visible_when:
    | {
        op: 'always'
      }
    | {
        op: 'never'
      }
    | {
        op: 'not'
        term: Predicate1
      }
    | {
        op: 'all'
        /**
         * The terms.
         */
        terms: Predicate[]
      }
    | {
        op: 'any'
        /**
         * The terms.
         */
        terms: Predicate[]
      }
    | {
        /**
         * The capability.
         */
        capability:
          | 'metadata.match'
          | 'presentation.declarative'
          | 'broker.semantic_events'
          | 'terminal.stream'
          | 'terminal.transcript_tail'
          | 'terminal.input'
          | 'filesystem.read'
          | 'network.outbound'
          | 'process.observe'
          | 'upstream.action'
          | 'approval.decode'
          | 'approval.respond'
          | 'native_bridge.install'
          | 'command_integration.launch'
          | 'launch.probe'
        op: 'capability'
        /**
         * The state it must be in.
         */
        state:
          | 'qualified_available'
          | 'version_qualified'
          | 'missing_installation'
          | 'permission_required'
          | 'incompatible'
          | 'temporarily_unavailable'
          | 'not_tested'
      }
    | {
        op: 'grant'
        /**
         * The right.
         */
        right:
          | 'session.view'
          | 'terminal.input'
          | 'terminal.geometry'
          | 'terminal.geometry.transfer'
          | 'terminal.palette'
          | 'agent.prompt'
          | 'agent.cancel'
          | 'agent.approval.respond'
          | 'question.respond'
          | 'files.read'
          | 'files.upload'
          | 'files.apply_diff'
          | 'project.create'
          | 'workspace.manage'
          | 'changeset.create'
          | 'session.create'
          | 'session.rename'
          | 'session.close'
          | 'session.share'
          | 'automation.manage'
          | 'host.manage'
          | 'voice.use'
      }
    | {
        op: 'binding'
        /**
         * The state.
         */
        state: 'bound' | 'upstream_busy' | 'awaiting_person' | 'disabled' | 'native_only_volatile'
      }
    | {
        /**
         * The node.
         */
        node_id: string
        op: 'node_present'
      }
    | {
        /**
         * The fact.
         */
        flag:
          | 'pending_approval'
          | 'draft_not_empty'
          | 'compact_layout'
          | 'transfer_in_progress'
          | 'holds_input_lease'
        op: 'flag'
      }
    | {
        op: 'pending_approval_for'
        /**
         * The upstream approval request.
         */
        request_id: string
      }
}
/**
 * One declarative control.
 */
export interface Control2 {
  /**
   * The description a screen reader announces.
   */
  accessible_description: string
  /**
   * The registered action this control invokes.
   */
  action_id: string
  /**
   * The reason shown while the control is disabled.
   */
  disabled_reason: DisabledReason | null
  /**
   * When the control is present but not usable.
   */
  enabled_when:
    | {
        op: 'always'
      }
    | {
        op: 'never'
      }
    | {
        op: 'not'
        term: Predicate1
      }
    | {
        op: 'all'
        /**
         * The terms.
         */
        terms: Predicate[]
      }
    | {
        op: 'any'
        /**
         * The terms.
         */
        terms: Predicate[]
      }
    | {
        /**
         * The capability.
         */
        capability:
          | 'metadata.match'
          | 'presentation.declarative'
          | 'broker.semantic_events'
          | 'terminal.stream'
          | 'terminal.transcript_tail'
          | 'terminal.input'
          | 'filesystem.read'
          | 'network.outbound'
          | 'process.observe'
          | 'upstream.action'
          | 'approval.decode'
          | 'approval.respond'
          | 'native_bridge.install'
          | 'command_integration.launch'
          | 'launch.probe'
        op: 'capability'
        /**
         * The state it must be in.
         */
        state:
          | 'qualified_available'
          | 'version_qualified'
          | 'missing_installation'
          | 'permission_required'
          | 'incompatible'
          | 'temporarily_unavailable'
          | 'not_tested'
      }
    | {
        op: 'grant'
        /**
         * The right.
         */
        right:
          | 'session.view'
          | 'terminal.input'
          | 'terminal.geometry'
          | 'terminal.geometry.transfer'
          | 'terminal.palette'
          | 'agent.prompt'
          | 'agent.cancel'
          | 'agent.approval.respond'
          | 'question.respond'
          | 'files.read'
          | 'files.upload'
          | 'files.apply_diff'
          | 'project.create'
          | 'workspace.manage'
          | 'changeset.create'
          | 'session.create'
          | 'session.rename'
          | 'session.close'
          | 'session.share'
          | 'automation.manage'
          | 'host.manage'
          | 'voice.use'
      }
    | {
        op: 'binding'
        /**
         * The state.
         */
        state: 'bound' | 'upstream_busy' | 'awaiting_person' | 'disabled' | 'native_only_volatile'
      }
    | {
        /**
         * The node.
         */
        node_id: string
        op: 'node_present'
      }
    | {
        /**
         * The fact.
         */
        flag:
          | 'pending_approval'
          | 'draft_not_empty'
          | 'compact_layout'
          | 'transfer_in_progress'
          | 'holds_input_lease'
        op: 'flag'
      }
    | {
        op: 'pending_approval_for'
        /**
         * The upstream approval request.
         */
        request_id: string
      }
  /**
   * The standard icon.
   */
  icon:
    | 'play'
    | 'stop'
    | 'pause'
    | 'check'
    | 'cross'
    | 'retry'
    | 'open'
    | 'copy'
    | 'attachment'
    | 'file'
    | 'folder'
    | 'diff'
    | 'terminal'
    | 'tool'
    | 'warning'
    | 'info'
    | 'error'
    | 'settings'
    | 'search'
    | 'person'
    | 'question'
    | 'send'
  /**
   * The stable identifier.
   */
  id: string
  /**
   * A short display name. One line, no control or bidirectional characters.
   */
  label: string
  parameters: ParameterSchema1
  /**
   * How prominently a client presents it.
   */
  priority: 'primary' | 'secondary' | 'overflow' | 'destructive'
  /**
   * The revision of this control.
   */
  revision: string
  /**
   * One term of a visibility predicate.
   */
  visible_when:
    | {
        op: 'always'
      }
    | {
        op: 'never'
      }
    | {
        op: 'not'
        term: Predicate1
      }
    | {
        op: 'all'
        /**
         * The terms.
         */
        terms: Predicate[]
      }
    | {
        op: 'any'
        /**
         * The terms.
         */
        terms: Predicate[]
      }
    | {
        /**
         * The capability.
         */
        capability:
          | 'metadata.match'
          | 'presentation.declarative'
          | 'broker.semantic_events'
          | 'terminal.stream'
          | 'terminal.transcript_tail'
          | 'terminal.input'
          | 'filesystem.read'
          | 'network.outbound'
          | 'process.observe'
          | 'upstream.action'
          | 'approval.decode'
          | 'approval.respond'
          | 'native_bridge.install'
          | 'command_integration.launch'
          | 'launch.probe'
        op: 'capability'
        /**
         * The state it must be in.
         */
        state:
          | 'qualified_available'
          | 'version_qualified'
          | 'missing_installation'
          | 'permission_required'
          | 'incompatible'
          | 'temporarily_unavailable'
          | 'not_tested'
      }
    | {
        op: 'grant'
        /**
         * The right.
         */
        right:
          | 'session.view'
          | 'terminal.input'
          | 'terminal.geometry'
          | 'terminal.geometry.transfer'
          | 'terminal.palette'
          | 'agent.prompt'
          | 'agent.cancel'
          | 'agent.approval.respond'
          | 'question.respond'
          | 'files.read'
          | 'files.upload'
          | 'files.apply_diff'
          | 'project.create'
          | 'workspace.manage'
          | 'changeset.create'
          | 'session.create'
          | 'session.rename'
          | 'session.close'
          | 'session.share'
          | 'automation.manage'
          | 'host.manage'
          | 'voice.use'
      }
    | {
        op: 'binding'
        /**
         * The state.
         */
        state: 'bound' | 'upstream_busy' | 'awaiting_person' | 'disabled' | 'native_only_volatile'
      }
    | {
        /**
         * The node.
         */
        node_id: string
        op: 'node_present'
      }
    | {
        /**
         * The fact.
         */
        flag:
          | 'pending_approval'
          | 'draft_not_empty'
          | 'compact_layout'
          | 'transfer_in_progress'
          | 'holds_input_lease'
        op: 'flag'
      }
    | {
        op: 'pending_approval_for'
        /**
         * The upstream approval request.
         */
        request_id: string
      }
}
/**
 * One declarative control.
 */
export interface Control3 {
  /**
   * The description a screen reader announces.
   */
  accessible_description: string
  /**
   * The registered action this control invokes.
   */
  action_id: string
  /**
   * The reason shown while the control is disabled.
   */
  disabled_reason: DisabledReason | null
  /**
   * When the control is present but not usable.
   */
  enabled_when:
    | {
        op: 'always'
      }
    | {
        op: 'never'
      }
    | {
        op: 'not'
        term: Predicate1
      }
    | {
        op: 'all'
        /**
         * The terms.
         */
        terms: Predicate[]
      }
    | {
        op: 'any'
        /**
         * The terms.
         */
        terms: Predicate[]
      }
    | {
        /**
         * The capability.
         */
        capability:
          | 'metadata.match'
          | 'presentation.declarative'
          | 'broker.semantic_events'
          | 'terminal.stream'
          | 'terminal.transcript_tail'
          | 'terminal.input'
          | 'filesystem.read'
          | 'network.outbound'
          | 'process.observe'
          | 'upstream.action'
          | 'approval.decode'
          | 'approval.respond'
          | 'native_bridge.install'
          | 'command_integration.launch'
          | 'launch.probe'
        op: 'capability'
        /**
         * The state it must be in.
         */
        state:
          | 'qualified_available'
          | 'version_qualified'
          | 'missing_installation'
          | 'permission_required'
          | 'incompatible'
          | 'temporarily_unavailable'
          | 'not_tested'
      }
    | {
        op: 'grant'
        /**
         * The right.
         */
        right:
          | 'session.view'
          | 'terminal.input'
          | 'terminal.geometry'
          | 'terminal.geometry.transfer'
          | 'terminal.palette'
          | 'agent.prompt'
          | 'agent.cancel'
          | 'agent.approval.respond'
          | 'question.respond'
          | 'files.read'
          | 'files.upload'
          | 'files.apply_diff'
          | 'project.create'
          | 'workspace.manage'
          | 'changeset.create'
          | 'session.create'
          | 'session.rename'
          | 'session.close'
          | 'session.share'
          | 'automation.manage'
          | 'host.manage'
          | 'voice.use'
      }
    | {
        op: 'binding'
        /**
         * The state.
         */
        state: 'bound' | 'upstream_busy' | 'awaiting_person' | 'disabled' | 'native_only_volatile'
      }
    | {
        /**
         * The node.
         */
        node_id: string
        op: 'node_present'
      }
    | {
        /**
         * The fact.
         */
        flag:
          | 'pending_approval'
          | 'draft_not_empty'
          | 'compact_layout'
          | 'transfer_in_progress'
          | 'holds_input_lease'
        op: 'flag'
      }
    | {
        op: 'pending_approval_for'
        /**
         * The upstream approval request.
         */
        request_id: string
      }
  /**
   * The standard icon.
   */
  icon:
    | 'play'
    | 'stop'
    | 'pause'
    | 'check'
    | 'cross'
    | 'retry'
    | 'open'
    | 'copy'
    | 'attachment'
    | 'file'
    | 'folder'
    | 'diff'
    | 'terminal'
    | 'tool'
    | 'warning'
    | 'info'
    | 'error'
    | 'settings'
    | 'search'
    | 'person'
    | 'question'
    | 'send'
  /**
   * The stable identifier.
   */
  id: string
  /**
   * A short display name. One line, no control or bidirectional characters.
   */
  label: string
  parameters: ParameterSchema1
  /**
   * How prominently a client presents it.
   */
  priority: 'primary' | 'secondary' | 'overflow' | 'destructive'
  /**
   * The revision of this control.
   */
  revision: string
  /**
   * One term of a visibility predicate.
   */
  visible_when:
    | {
        op: 'always'
      }
    | {
        op: 'never'
      }
    | {
        op: 'not'
        term: Predicate1
      }
    | {
        op: 'all'
        /**
         * The terms.
         */
        terms: Predicate[]
      }
    | {
        op: 'any'
        /**
         * The terms.
         */
        terms: Predicate[]
      }
    | {
        /**
         * The capability.
         */
        capability:
          | 'metadata.match'
          | 'presentation.declarative'
          | 'broker.semantic_events'
          | 'terminal.stream'
          | 'terminal.transcript_tail'
          | 'terminal.input'
          | 'filesystem.read'
          | 'network.outbound'
          | 'process.observe'
          | 'upstream.action'
          | 'approval.decode'
          | 'approval.respond'
          | 'native_bridge.install'
          | 'command_integration.launch'
          | 'launch.probe'
        op: 'capability'
        /**
         * The state it must be in.
         */
        state:
          | 'qualified_available'
          | 'version_qualified'
          | 'missing_installation'
          | 'permission_required'
          | 'incompatible'
          | 'temporarily_unavailable'
          | 'not_tested'
      }
    | {
        op: 'grant'
        /**
         * The right.
         */
        right:
          | 'session.view'
          | 'terminal.input'
          | 'terminal.geometry'
          | 'terminal.geometry.transfer'
          | 'terminal.palette'
          | 'agent.prompt'
          | 'agent.cancel'
          | 'agent.approval.respond'
          | 'question.respond'
          | 'files.read'
          | 'files.upload'
          | 'files.apply_diff'
          | 'project.create'
          | 'workspace.manage'
          | 'changeset.create'
          | 'session.create'
          | 'session.rename'
          | 'session.close'
          | 'session.share'
          | 'automation.manage'
          | 'host.manage'
          | 'voice.use'
      }
    | {
        op: 'binding'
        /**
         * The state.
         */
        state: 'bound' | 'upstream_busy' | 'awaiting_person' | 'disabled' | 'native_only_volatile'
      }
    | {
        /**
         * The node.
         */
        node_id: string
        op: 'node_present'
      }
    | {
        /**
         * The fact.
         */
        flag:
          | 'pending_approval'
          | 'draft_not_empty'
          | 'compact_layout'
          | 'transfer_in_progress'
          | 'holds_input_lease'
        op: 'flag'
      }
    | {
        op: 'pending_approval_for'
        /**
         * The upstream approval request.
         */
        request_id: string
      }
}
/**
 * The complete set of execution limits one component instance runs under.
 */
export interface InstanceLimits {
  /**
   * The window the fault count is measured over.
   */
  fault_window_ms: string
  /**
   * Faults within `fault_window_ms` that disable the binding.
   */
  faults_before_disable: number
  /**
   * Deadline in milliseconds for `decode-request` and `encode-response`.
   */
  interpretation_deadline_ms: string
  /**
   * Linear memory in bytes.
   */
  memory_bytes: string
  /**
   * Deadline in milliseconds for `observe` and `prepare-action`.
   */
  observation_deadline_ms: string
  /**
   * Size in bytes of the bounded observation queue.
   */
  observation_queue_bytes: string
  /**
   * Maximum bytes one call may return.
   */
  output_bytes_per_call: string
  /**
   * Deadline in milliseconds for `snapshot`.
   */
  snapshot_deadline_ms: string
}
/**
 * The identity of one executable plugin package, as a host records it.
 */
export interface PluginIdentity {
  /**
   * A SHA-256 digest as 64 lower-case hexadecimal characters.
   */
  package_hash: string
  /**
   * A plugin identifier from its manifest.
   */
  plugin_id: string
  /**
   * The catalogue generation the package was resolved against.
   */
  repository_generation: string
  /**
   * An exact semantic version, such as 1.4.0 or 2.0.0-rc.1.
   */
  version: string
}
/**
 * The `plugin.json` manifest.
 */
export interface PluginManifest {
  /**
   * The ACP launch, where the package declares one: the variables the host copies from the
   * person's shell into the agent's start, the ones it sets itself and the platforms it starts
   * the agent on in ACP mode.
   *
   * A package that declares none leaves the member out, so a manifest written before the member
   * existed reads and hashes exactly as it did. A host reads one only from this verified
   * manifest, and only with `command_integration.launch` granted, `approval.decode` and
   * `approval.respond` granted and the owner's switch on.
   */
  acp_launch?: AcpLaunch | null
  /**
   * The actions a control may invoke.
   */
  actions: ActionDeclaration[]
  /**
   * How the package contributes attachments, where it does.
   */
  attachments: AttachmentContribution | null
  /**
   * What the package asks to be permitted.
   */
  capabilities: CapabilityRequest[]
  /**
   * The command integration, where the package declares one: the command it integrates, the
   * flags it adds to an interactive invocation and the variables it sets for it.
   *
   * A package that declares none leaves the member out, so a manifest written before the member
   * existed reads and hashes exactly as it did. A host applies one only from this verified
   * manifest and only with `command_integration.launch` granted.
   */
  command_integration?: CommandIntegration | null
  /**
   * The one-line catalogue description.
   */
  description: string
  /**
   * A short display name. One line, no control or bidirectional characters.
   */
  display_name: string
  /**
   * The launch probe, where the package declares one: the arguments the host runs the
   * application's own executable with before a launch the host starts and whenever its
   * diagnostics are read, and where in what it prints the mode the application runs in is.
   *
   * A package that declares none leaves the member out, so a manifest written before the member
   * existed reads and hashes exactly as it did. A host runs one only from this verified manifest
   * and only with `launch.probe` granted.
   */
  launch_probe?: LaunchProbe | null
  /**
   * The manifest format version.
   */
  manifest_version: number
  /**
   * The applications this package recognises.
   */
  match_rules: MatchRule[]
  /**
   * The native bridge recipe, where the package installs one.
   */
  native_bridge: NativeBridge | null
  /**
   * Every byte the package consists of.
   */
  payloads: PayloadRef[]
  /**
   * The platforms it supports.
   */
  platforms: PlatformSupport[]
  /**
   * The plugin name under that publisher. Immutable for the package's life.
   */
  plugin_name: string
  /**
   * The publisher that signs and maintains a package. Immutable for the package's life.
   */
  publisher_id: string
  /**
   * A semantic version range, such as '>=0.1, <0.2'. An unbounded range is rejected.
   */
  sdk_range: string
  source: SourcePin1
  /**
   * An exact semantic version, such as 1.4.0 or 2.0.0-rc.1.
   */
  version: string
  /**
   * A semantic version range, such as '>=0.1, <0.2'. An unbounded range is rejected.
   */
  wit_range: string
}
/**
 * What a package declares about starting its agent in ACP mode.
 */
export interface AcpLaunch {
  /**
   * The command name of the agent, with no directory.
   */
  command: string
  /**
   * The variables the host sets itself, in order.
   */
  constants: AcpConstant[]
  /**
   * What the package says the launch does and does not do, in its own words.
   */
  grant_statement: string
  /**
   * The variables the host copies from the person's shell into the agent's start, each only
   * when the shell has it. No other variable of the shell is copied, whatever its name.
   */
  passed_names: string[]
  /**
   * The operating systems the host starts the agent on in ACP mode.
   */
  platforms: OperatingSystem[]
  /**
   * The variables the person's shell must have, each non-empty, or the launch is refused. Each
   * is also a passed name.
   */
  required_names: string[]
}
/**
 * One variable the host sets in the agent's start.
 */
export interface AcpConstant {
  /**
   * The variable's name.
   */
  name: string
  /**
   * Its value, or [`PRIVATE_HOME_PLACEHOLDER`] alone.
   */
  value: string
}
/**
 * An action registered in the package manifest.
 *
 * Registration is what makes an action invocable. A control may name only a registered action,
 * so the effect class the broker enforces is always the one the publisher declared.
 */
export interface ActionDeclaration {
  /**
   * Whether the host asks the person to confirm before dispatch.
   */
  confirmation_required: boolean
  /**
   * Why the action exists, shown in the installation grant beside its effect class.
   */
  description: string
  /**
   * What the action does.
   */
  effect:
    | 'observe'
    | 'upstream.prompt'
    | 'upstream.cancel'
    | 'upstream.attachment'
    | 'approval.decode'
    | 'approval.respond'
    | 'terminal.input'
  /**
   * The action identifier a control names.
   */
  id: string
  /**
   * How it becomes an effect.
   */
  implementation:
    | {
        type: 'presentation'
      }
    | {
        type: 'component'
      }
    | {
        /**
         * Which declared parameter supplies each field of the request.
         */
        bindings: ParameterBinding[]
        /**
         * The method, as the connector table names it.
         */
        method: string
        type: 'upstream_method'
      }
    | {
        /**
         * The declared choice parameter that carries the decision.
         */
        decision: string
        type: 'decision_destination'
      }
    | {
        type: 'upstream_cancel'
      }
    | {
        /**
         * The template.
         */
        template: TextSegment[]
        type: 'terminal_text'
      }
  /**
   * The label a person reads.
   */
  label: string
  parameters: ParameterSchema2
}
/**
 * One declared parameter bound to a field of an upstream request.
 */
export interface ParameterBinding {
  field: FieldPath20
  /**
   * The declared parameter supplying the value.
   */
  parameter: string
}
/**
 * Where the value goes in the upstream request.
 */
export interface FieldPath20 {
  /**
   * The path segments, from the root of the message.
   */
  segments: FieldSegment[]
}
/**
 * The parameters it accepts.
 */
export interface ParameterSchema2 {
  /**
   * The parameters, in the order a client presents them.
   */
  parameters: ParameterDeclaration[]
}
/**
 * How a package contributes attachments to an upstream draft.
 *
 * Transfer, draft insertion, submission and upstream acceptance stay separate. The package
 * declares what it accepts and where anything leaves the host; it never receives the bytes.
 */
export interface AttachmentContribution {
  /**
   * The MIME types the upstream accepts, as exact types or `type/*` families.
   */
  accepted_media_types: string[]
  /**
   * The external service the bytes are uploaded to, where one is involved.
   *
   * A destination outside the host is disclosed before anything is submitted, because an
   * upload that leaves the machine is not made private by encrypted KalaReach routing.
   */
  external_destination: Label | null
  /**
   * How the attachment reaches the draft.
   */
  insertion: 'native_composer' | 'upstream_upload' | 'terminal_draft_path'
  /**
   * Maximum bytes per attachment the bound upstream execution accepts.
   */
  max_bytes: string
  /**
   * Maximum attachments per draft.
   */
  max_count: number
}
/**
 * What a package declares about the command it integrates.
 */
export interface CommandIntegration {
  /**
   * The application server the terminal speaks to, where the application has one.
   *
   * It states what the declaration asks of a host that runs such a server: the arguments the
   * command's own program is started with to make it, and which launches it serves. A host that
   * runs none runs the command as typed. A package that declares none leaves the member out, so
   * a manifest written before the member existed reads and hashes exactly as it did.
   */
  backend?: IntegrationBackend | null
  /**
   * The command name a person types, with no directory.
   */
  command: string
  /**
   * The flags the integration adds to an interactive invocation, each one element of the
   * argument vector, in the order they are added.
   */
  flags: string[]
  /**
   * What the package says its integration does, in its own words.
   */
  grant_statement: string
  /**
   * The environment variables the integration sets for that invocation, in order.
   */
  variables: IntegrationVariable[]
}
/**
 * The application server a command integration declares for the terminal to speak to.
 */
export interface IntegrationBackend {
  /**
   * The arguments the application's own executable is started with to make the server, in
   * order, each one argument element. The executable is the one the shell resolved for the
   * command; a package cannot name another.
   */
  arguments: string[]
  /**
   * The words that may follow the command name for a launch the server is declared for.
   *
   * A launch whose first word is absent, or one of these, and that types no option, is a plain
   * launch of the terminal. Any other launch (a subcommand that is not a terminal, an option,
   * a prompt) runs as typed, because the closed list is what the package qualified.
   *
   * Listing a word also says that the first bare word after it names a saved conversation the
   * launch works on (see [`IntegrationBackend::saved_conversation`]), whatever the word means
   * to the application. A second launch of that conversation on this host, in this session or in
   * another session of the same user, gets no second server and runs as typed.
   */
  launching_words: string[]
}
/**
 * One environment variable a command integration sets.
 */
export interface IntegrationVariable {
  /**
   * The variable's name.
   */
  name: string
  /**
   * Its value.
   */
  value: string
}
/**
 * What a package declares about reading the mode its application runs in.
 */
export interface LaunchProbe {
  /**
   * The arguments the host passes to the application's executable, each one element of the
   * argument vector, after the options it carries.
   */
  arguments: string[]
  /**
   * The option names, each taking one value, that the host copies with their values from the
   * launch's own arguments in front of `arguments`.
   */
  carried_options: string[]
  /**
   * The package summary. One line, no control or bidirectional characters.
   */
  grant_statement: string
  /**
   * An RFC 6901 JSON Pointer to the mode in the JSON the probe prints on standard output.
   */
  mode: string
  /**
   * The modes the application cannot run with in a Windows service session.
   */
  refused_in_service_session: string[]
}
/**
 * A native bridge installation recipe.
 *
 * Bridge code runs under the application's own permissions, outside Wasmtime. The installation
 * grant states that, which is why the recipe names its steps rather than running a script.
 */
export interface NativeBridge {
  /**
   * A short display name. One line, no control or bidirectional characters.
   */
  application: string
  /**
   * A semantic version range, such as '>=0.1, <0.2'. An unbounded range is rejected.
   */
  application_range: string
  /**
   * The package summary. One line, no control or bidirectional characters.
   */
  grant_statement: string
  /**
   * What installation does.
   */
  install: BridgeStep[]
  /**
   * What removal undoes, in the order it is applied.
   *
   * Every install step has a removal step. A recipe that installs something it cannot remove is
   * a recipe that leaves the application changed after the package is gone.
   */
  remove: BridgeRemoval[]
}
/**
 * Where the source came from.
 */
export interface SourcePin1 {
  /**
   * Where the source lives.
   */
  repository: string
  /**
   * The exact revision the package was built from.
   */
  revision: string
}
/**
 * The presentation manifest of one package.
 */
export interface PresentationManifest {
  /**
   * The revision this document as a whole is at.
   *
   * A delta names this revision as its base, so a client knows whether it can apply the delta
   * or must ask for a fresh snapshot.
   */
  base_revision: string
  /**
   * The manifest format version.
   */
  manifest_version: number
  /**
   * The document nodes, in presentation order.
   */
  nodes: DocumentNode[]
  voice: VoiceProjection
}
/**
 * The bounded projection a voice client receives.
 */
export interface VoiceProjection {
  /**
   * The controls voice offers as choices.
   */
  choice_controls: ControlId[]
  /**
   * The nodes voice refers to without reading out.
   */
  detail_nodes: NodeId[]
  /**
   * The nodes whose status voice announces.
   */
  status_nodes: NodeId[]
}
/**
 * The budgets a host sets when it enrols a repository.
 */
export interface RepositoryBudgets {
  /**
   * Whether every referenced payload is fetched rather than only what is installed.
   */
  full_offline_mirror: boolean
  /**
   * Maximum bytes of catalogue metadata one sync fetches, the index among them.
   */
  metadata_bytes: string
  /**
   * Maximum number of index entries.
   */
  metadata_entries: string
  /**
   * Maximum bytes of cached payloads, the packages extracted from them and a package being
   * staged.
   */
  payload_cache_bytes: string
  /**
   * How many accepted generations are kept, the one in use among them. At least one.
   */
  retained_generations: string
  /**
   * Maximum bytes of metadata kept: the trust checkpoint and every kept generation's index.
   */
  retained_metadata_bytes: string
}
/**
 * A node whose kind this build does not know.
 *
 * A client renders it as an unsupported-content block. It carries no body and therefore no
 * action: a newer package cannot reach a hidden action through a node an older client cannot
 * read.
 */
export interface UnsupportedNode {
  /**
   * The stable identifier of one document node.
   */
  id: string
  /**
   * The kind the document claimed, for the unsupported-content block to name.
   */
  kind: string
  /**
   * The revision of the node that could not be read.
   */
  revision: string
}
/**
 * Everything validation found.
 */
export interface Report {
  /**
   * The findings, in the order they were produced.
   */
  findings: Finding[]
}
/**
 * One thing wrong with a package.
 */
export interface Finding {
  /**
   * What kind of thing it is.
   */
  code:
    | 'directory_unreadable'
    | 'manifest_missing'
    | 'manifest_unreadable'
    | 'manifest_version_unsupported'
    | 'unsafe_path'
    | 'not_a_regular_file'
    | 'case_colliding_path'
    | 'duplicate_path'
    | 'undeclared_file'
    | 'missing_payload'
    | 'size_mismatch'
    | 'digest_mismatch'
    | 'package_too_large'
    | 'too_many_files'
    | 'unbounded_version_range'
    | 'version_range_excludes_host'
    | 'no_match_rules'
    | 'no_platforms'
    | 'duplicate_action_id'
    | 'action_not_registered'
    | 'effect_without_capability'
    | 'duplicate_capability'
    | 'bridge_without_capability'
    | 'attachment_without_capability'
    | 'predicate_invalid'
    | 'parameter_schema_invalid'
    | 'document_too_large'
    | 'voice_projection_unknown'
    | 'connector_table_invalid'
    | 'connector_method_unrouted'
    | 'connector_payload_missing'
    | 'connector_undeclared'
    | 'connector_plugin_mismatch'
    | 'unknown_effect_class'
    | 'unknown_capability'
    | 'name_not_utf8'
    | 'duplicate_member'
    | 'payload_role_invalid'
    | 'implementation_mismatch'
    | 'implementation_unsatisfied'
    | 'bridge_recipe_invalid'
    | 'duplicate_element_id'
    | 'control_parameters_widen'
    | 'qualification_invalid'
    | 'integration_without_capability'
    | 'integration_invalid'
    | 'launch_probe_without_capability'
    | 'launch_probe_invalid'
    | 'acp_launch_without_capability'
    | 'acp_launch_invalid'
  /**
   * What exactly is wrong.
   */
  detail: string
  /**
   * Where in the package it is, where it is in one place.
   */
  path?: string | null
}
