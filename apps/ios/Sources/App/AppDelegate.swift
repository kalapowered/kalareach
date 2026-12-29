// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

import Network
import SwiftUI
import UserNotifications

@MainActor
enum Launch {
    case ready(AppModel)
    case failed(String)
}

@MainActor @Observable
final class AppDelegate: NSObject, UIApplicationDelegate {
    private(set) var launch = Launch.failed("")
    @ObservationIgnored private let network = NWPathMonitor()

    func application(
        _ application: UIApplication,
        didFinishLaunchingWithOptions options: [UIApplication.LaunchOptionsKey: Any]? = nil
    ) -> Bool {
        start()
        UNUserNotificationCenter.current().delegate = self
        watchNetwork()
        return true
    }

    func start() {
        #if DEBUG
        if let fake = FakeCore.fromArguments() {
            launch = .ready(AppModel(core: fake))
            return
        }
        #endif
        FirstStart.wipeIfNew()
        do {
            launch = .ready(AppModel(core: try Core(setup: Self.setup(), keep: KeychainStore())))
        } catch {
            launch = .failed(Trouble.words(error))
        }
    }

    private static func setup() -> CoreSetup {
        let folder = URL.applicationSupportDirectory.appending(path: "core", directoryHint: .isDirectory)
        try? FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        let info = Bundle.main.infoDictionary
        let version = info?["CFBundleShortVersionString"] as? String ?? "0"
        let build = info?["CFBundleVersion"] as? String ?? "0"
        return CoreSetup(
            folder: folder.path, phone: UIDevice.current.name,
            system: "\(UIDevice.current.systemName) \(UIDevice.current.systemVersion)",
            version: "\(version) (\(build))")
    }

    /// The core reconnects at once when Wi-Fi and mobile data change places.
    private func watchNetwork() {
        network.pathUpdateHandler = { [weak self] _ in
            onMain { [weak self] in
                if case .ready(let model) = self?.launch { model.core.networkChanged() }
            }
        }
        network.start(queue: DispatchQueue(label: "to.kala.reach.network"))
    }

    func application(_ application: UIApplication, didRegisterForRemoteNotificationsWithDeviceToken token: Data) {
        guard case .ready(let model) = launch else { return }
        PushHooks.registered(token: token, core: model.core)
    }
}

extension AppDelegate: UNUserNotificationCenterDelegate {
    nonisolated func userNotificationCenter(
        _ center: UNUserNotificationCenter, willPresent notification: UNNotification
    ) async -> UNNotificationPresentationOptions {
        let info = notification.request.content.userInfo
        let machine = info["machine"] as? String
        let session = info["session"] as? String
        let visible = await MainActor.run {
            guard case .ready(let model) = launch, let machine, let session else { return false }
            return model.onScreen == SessionRef(machine: machine, session: session)
        }
        // What is on screen needs no banner over it.
        return visible ? [] : [.banner, .list, .sound]
    }

    nonisolated func userNotificationCenter(
        _ center: UNUserNotificationCenter, didReceive response: UNNotificationResponse
    ) async {
        let info = response.notification.request.content.userInfo
        let machine = info["machine"] as? String
        let session = info["session"] as? String
        let ask = info["ask"] as? String
        guard response.actionIdentifier == UNNotificationDefaultActionIdentifier else {
            await PushHooks.handle(response)
            return
        }
        await MainActor.run {
            guard case .ready(let model) = launch else { return }
            if let ask { model.bringBack(ask) }
            if let machine, let session { model.open(SessionRef(machine: machine, session: session)) }
        }
    }
}
