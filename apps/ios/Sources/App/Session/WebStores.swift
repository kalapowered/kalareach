// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// Each computer's web apps keep their cookies and storage apart: to the web view they all look like
// "localhost".

import WebKit

@MainActor
enum WebStores {
    static func store(of machine: String) -> WKWebsiteDataStore { WKWebsiteDataStore(forIdentifier: id(machine)) }

    /// Removes what was kept for computers that this phone no longer knows.
    static func keep(only machines: [String]) async {
        let kept = Set(machines.map(id))
        for old in await WKWebsiteDataStore.allDataStoreIdentifiers where !kept.contains(old) {
            try? await WKWebsiteDataStore.remove(forIdentifier: old)
        }
    }

    /// The core names the store: a UUID, the same for as long as the computer has its key.
    private static func id(_ machine: String) -> UUID { UUID(uuidString: webStore(machine: machine))! }
}
