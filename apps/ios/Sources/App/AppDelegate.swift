// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

import Network
import SwiftUI
@preconcurrency import UserNotifications

@MainActor
enum Launch {
    case ready(AppModel)
    case failed(String)
}

@MainActor @Observable
final class AppDelegate: NSObject, UIApplicationDelegate {
    private(set) var launch = Launch.failed("")
    @ObservationIgnored private let network = NWPathMonitor()
    /// Whether this phone has a network, once iOS has said so.
    @ObservationIgnored private var online: Bool?
    @ObservationIgnored private var losing: Task<Void, Never>?

    func application(
        _ application: UIApplication,
        didFinishLaunchingWithOptions options: [UIApplication.LaunchOptionsKey: Any]? = nil
    ) -> Bool {
        // Before the core starts: a notification that opened the app must find somebody listening.
        UNUserNotificationCenter.current().delegate = self
        Attach.discardAll()
        start()
        watchNetwork()
        return true
    }

    func start() {
        #if DEBUG
        if let fake = FakeCore.fromArguments() {
            let keeps = ProcessInfo.processInfo.arguments.contains("-keeps")
            // What an earlier test put off, and where it was.
            if ProcessInfo.processInfo.arguments.contains("-forgets") {
                Kept.discard()
                UserDefaults.standard.removeObject(forKey: AppModel.putOffKey)
            }
            // As an app before 2027 left it.
            if ProcessInfo.processInfo.arguments.contains("-older") {
                var kept = Kept.read()
                kept.answers = Dictionary(uniqueKeysWithValues: kept.answers.map { ("\($0.key)/1767168000000", $0.value) })
                kept.write()
            }
            let model = AppModel(core: fake, keeps: keeps)
            launch = .ready(model)
            // As when the notification of the command that Claude Code asks for is tapped.
            if ProcessInfo.processInfo.arguments.contains("-tapped") {
                Task {
                    while !model.askUp { try? await Task.sleep(for: .seconds(1)) }
                    try? await Task.sleep(for: .seconds(4))
                    await follow(FakeData.notification, model)
                }
            }
            // The same, tapped while the app is away.
            if ProcessInfo.processInfo.arguments.contains("-tapped-outside") {
                Task {
                    for await _ in NotificationCenter.default.notifications(named: UIApplication.willEnterForegroundNotification) {
                        return await follow(FakeData.notification, model)
                    }
                }
            }
            return
        }
        #endif
        guard FirstStart.wipeIfNew() else {
            launch = .failed("This iPhone's keychain didn't answer.")
            return
        }
        do {
            let core = try Core(setup: try Self.setup(), keep: KeychainStore())
            // iOS says it only once, and a start before the phone is first unlocked fails.
            if let online { core.networkChanged(online: online) }
            launch = .ready(AppModel(core: core))
        } catch {
            launch = .failed(Trouble.words(error))
        }
    }

    private static func setup() throws -> CoreSetup {
        var folder = URL.applicationSupportDirectory.appending(path: "core", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        // It holds the last items of each conversation, which don't belong in a backup.
        var kept = URLResourceValues()
        kept.isExcludedFromBackup = true
        try folder.setResourceValues(kept)
        let info = Bundle.main.infoDictionary
        let version = info?["CFBundleShortVersionString"] as? String ?? "0"
        let build = info?["CFBundleVersion"] as? String ?? "0"
        return CoreSetup(
            folder: folder.path, phone: DeviceName.model,
            system: "\(UIDevice.current.systemName) \(UIDevice.current.systemVersion)",
            version: "\(version) (\(build))")
    }

    /// The core reconnects at once when Wi-Fi and mobile data change places, and says so when this
    /// phone has neither.
    private func watchNetwork() {
        network.pathUpdateHandler = { [weak self] path in
            let online = path.status != .unsatisfied
            onMain { [weak self] in self?.networkChanged(online) }
        }
        network.start(queue: DispatchQueue(label: "to.kala.reach.network"))
    }

    private func networkChanged(_ online: Bool) {
        losing?.cancel()
        guard !online else { return tellNetwork(true) }
        // On the way from Wi-Fi to mobile data there may be none for a moment, and that is no news.
        losing = Task {
            try? await Task.sleep(for: .milliseconds(500))
            // Also when the network came back after the wait and before this had its turn.
            guard !Task.isCancelled else { return }
            tellNetwork(false)
        }
    }

    private func tellNetwork(_ online: Bool) {
        self.online = online
        if case .ready(let model) = launch { model.core.networkChanged(online: online) }
    }

    func application(_ application: UIApplication, didRegisterForRemoteNotificationsWithDeviceToken token: Data) {
        guard case .ready(let model) = launch else { return }
        PushHooks.registered(token: token, core: model.core)
    }

    func application(_ application: UIApplication, didFailToRegisterForRemoteNotificationsWithError error: any Error) {
        Registration.shared.ended("Apple couldn't register this phone for notifications. Check that it's online, then try again.")
    }

    /// A quiet push from a machine.
    func application(
        _ application: UIApplication, didReceiveRemoteNotification userInfo: [AnyHashable: Any]
    ) async -> UIBackgroundFetchResult {
        await PushHooks.arrived(userInfo)
    }
}

extension AppDelegate: @preconcurrency UNUserNotificationCenterDelegate {
    // On the main actor: the system wants its completion handlers called there.
    func userNotificationCenter(
        _ center: UNUserNotificationCenter, willPresent notification: UNNotification
    ) async -> UNNotificationPresentationOptions {
        let info = notification.request.content.userInfo
        // Something joined the account: the app shows that itself. That everybody was signed out
        // of it, the notice says.
        if let joined = info["kr_joined"] as? String, case .ready(let model) = launch {
            try? await model.core.refreshAccount()
            if joined != "nobody" { return [] }
        }
        // A push's words come from outside and could name a number, so none shows over numbers.
        // That everybody was signed out is kept in the list, to be read afterwards.
        if case .ready(let model) = launch, model.comparing {
            return info["kr_joined"] != nil ? [.list] : []
        }
        // What is on screen needs no banner over it. What became of a button always does.
        if info["outcome"] == nil, case .ready(let model) = launch,
           let machine = info["machine"] as? String, let session = info["session"] as? String,
           model.onScreen == SessionRef(machine: machine, session: session) {
            return []
        }
        return [.banner, .list, .sound]
    }

    func userNotificationCenter(
        _ center: UNUserNotificationCenter, didReceive response: UNNotificationResponse
    ) async {
        guard [UNNotificationDefaultActionIdentifier, PushCategories.open].contains(response.actionIdentifier) else {
            let model: AppModel? = if case .ready(let model) = launch { model } else { nil }
            await PushHooks.handle(response, model)
            return
        }
        guard case .ready(let model) = launch else { return }
        await follow(response.notification.request.content.userInfo, model)
    }

    /// The tap says where to go.
    private func follow(_ info: [AnyHashable: Any], _ model: AppModel) async {
        model.clearAway()
        if info["kr_joined"] != nil {
            if info["kr_joined"] as? String == "phone", !model.accountShown {
                // Its card rises with the numbers on it, once the account says that it is there.
                model.askAgain()
                try? await model.core.refreshAccount()
                model.offerIfNew()
                if model.join != nil { return }
            }
            // The account page has the new one, with its button.
            model.accountShown = true
            if model.hasMachines { model.path = [.account] } else { model.accountSheet = true }
            try? await model.core.refreshAccount()
            return
        }
        guard let machine = info["machine"] as? String else { return }
        if let session = info["session"] as? String, !session.isEmpty {
            let ref = SessionRef(machine: machine, session: session)
            if let ask = info["ask"] as? String {
                model.openAsk(OpenAsk.key(machine, ask), of: ref)
            } else {
                model.open(ref)
            }
        } else {
            // A new phone: the machine's page lists them.
            model.path = [.machine(machine)]
        }
    }
}
