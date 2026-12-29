// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// An earlier app had this bundle id, and its keychain items and files survive the update. They are
// removed once, before the core reads anything. The marker is in the keychain because preferences
// read as empty on a phone that isn't unlocked yet, which would look like a new install.

import Foundation
import Security
import UserNotifications

enum FirstStart {
    private static var marker: [String: Any] {
        [kSecClass as String: kSecClassGenericPassword,
         kSecAttrService as String: "to.kala.reach.install.1",
         kSecAttrAccount as String: "done"]
    }

    /// False if the marker couldn't be written. Nothing may be stored then, or the next start would
    /// wipe it as an earlier app's.
    static func wipeIfNew() -> Bool {
        // Only "not found" means new. A locked keychain says something else: then nothing is touched,
        // and nothing is stored either.
        let found = SecItemCopyMatching(marker as CFDictionary, nil)
        guard found == errSecItemNotFound else { return found == errSecSuccess }
        for kind in [kSecClassGenericPassword, kSecClassInternetPassword, kSecClassKey,
                     kSecClassCertificate, kSecClassIdentity] {
            SecItemDelete([kSecClass as String: kind,
                           kSecAttrSynchronizable as String: kSecAttrSynchronizableAny] as CFDictionary)
        }
        let files = FileManager.default
        let home = URL(fileURLWithPath: NSHomeDirectory())
        for folder in ["Documents", "Library/Application Support", "Library/Caches", "tmp"] {
            let url = home.appendingPathComponent(folder)
            for item in (try? files.contentsOfDirectory(at: url, includingPropertiesForKeys: nil)) ?? [] {
                try? files.removeItem(at: item)
            }
        }
        if let domain = Bundle.main.bundleIdentifier { UserDefaults.standard.removePersistentDomain(forName: domain) }
        let center = UNUserNotificationCenter.current()
        center.removeAllDeliveredNotifications()
        center.removeAllPendingNotificationRequests()
        var add = marker
        add[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
        return SecItemAdd(add as CFDictionary, nil) == errSecSuccess
    }
}
