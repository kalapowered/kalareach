// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Each computer's web apps keep their cookies and storage apart: to the web view they all look like
// "localhost".

import WebKit

@MainActor
enum WebStores {
    private static let key = "web.stores"
    /// The computers for which a store was made, so that one that is gone can be tidied away.
    private static var made: [String] { UserDefaults.standard.stringArray(forKey: key) ?? [] }

    static func store(of machine: String) -> WKWebsiteDataStore {
        if !made.contains(machine) { UserDefaults.standard.set(made + [machine], forKey: key) }
        return WKWebsiteDataStore(forIdentifier: id(machine))
    }

    /// Removes what was kept for computers that this phone no longer knows.
    static func keep(only machines: [String]) async {
        let gone = made.filter { !machines.contains($0) }
        // Most starts have nothing to remove, and leave WebKit alone.
        guard !gone.isEmpty else { return }
        // At the app's start nothing has set WebKit up yet, and its calls about stores crash before.
        _ = WKWebsiteDataStore.default()
        for machine in gone {
            do { try await WKWebsiteDataStore.remove(forIdentifier: id(machine)) } catch { continue }
            UserDefaults.standard.set(made.filter { $0 != machine }, forKey: key)
        }
    }

    /// The core names the store: a UUID, the same for as long as the computer has its key.
    private static func id(_ machine: String) -> UUID { UUID(uuidString: webStore(machine: machine))! }
}
