/**
 * `@kalareach/protocol`
 *
 * Generated TypeScript types for the KalaReach wire contract, a KR-CBOR-1 codec that produces the
 * same bytes as the Rust implementation, the JSON representation adapter, and hand-written builders
 * of the exact bytes that are signed or digested for the relay, account, service-credential and
 * push objects of a managed service, and for its mailbox, authority-feed and backup records.
 *
 * Rust is canonical. The types in `./generated/protocol.js` come from
 * `schema/kalareach-protocol.schema.json`, which the Rust crate generates. Both steps are checked,
 * so this package cannot drift from the host implementation.
 */

export * from './cbor/errors.js'
export * from './cbor/limits.js'
export * from './cbor/value.js'
export * from './cbor/decode.js'
export * from './cbor/encode.js'
export * from './json.js'
export * from './relay.js'
export * from './accounts.js'
export * from './origin.js'
export * from './agent.js'
export * from './service.js'
export * from './push.js'
export * from './services.js'
export type * from './generated/protocol.js'
