// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The core's small secrets. The app and the notification extensions read them from a shared group.
// Readable after the first unlock, so a locked phone can still open a push, and never leaves it.

import Foundation
import Security

final class KeychainStore: SecretStore {
    static let service = "to.kala.reach.secret"

    private let group = Bundle.main.object(forInfoDictionaryKey: "KRKeychainGroup") as? String

    private func query(_ name: String) -> [String: Any] {
        var query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: Self.service,
            kSecAttrAccount as String: name,
        ]
        if let group, !group.isEmpty { query[kSecAttrAccessGroup as String] = group }
        return query
    }

    /// Nothing only when there is certainly no such item, because the core then makes a new one.
    func load(name: String) throws -> Data? {
        var q = query(name)
        q[kSecReturnData as String] = true
        var out: CFTypeRef?
        switch SecItemCopyMatching(q as CFDictionary, &out) {
        case errSecSuccess: return out as? Data
        case errSecItemNotFound: return nil
        default: throw Unreadable.Locked
        }
    }

    func save(name: String, value: Data) -> Bool {
        let update: [String: Any] = [kSecValueData as String: value]
        let status = SecItemUpdate(query(name) as CFDictionary, update as CFDictionary)
        if status == errSecSuccess { return true }
        guard status == errSecItemNotFound else { return false }
        return add(name: name, value: value)
    }

    /// Keeps a value under a name that has none yet. One that is there stays.
    func add(name: String, value: Data) -> Bool {
        var add = query(name)
        add[kSecValueData as String] = value
        add[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
        return SecItemAdd(add as CFDictionary, nil) == errSecSuccess
    }

    func delete(name: String) {
        SecItemDelete(query(name) as CFDictionary)
    }
}
