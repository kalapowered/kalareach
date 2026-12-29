// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The first screen: my machines with what runs on each, and Settings. The bar at the bottom floats
// over the list and the list ends above it, so nothing is ever hidden behind it.

import SwiftUI

struct HomeView: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        @Bindable var model = model
        NavigationStack(path: $model.path) {
            Group {
                switch model.tab {
                case .machines: MachinesList()
                case .settings: SettingsView()
                }
            }
            .background(Color.ground)
            .toolbar(.hidden, for: .navigationBar)
            // What scrolls up goes under the clock, not through it.
            .safeAreaInset(edge: .top, spacing: 0) {
                Color.clear.frame(height: 0).background(Color.ground, ignoresSafeAreaEdges: .top)
            }
            .safeAreaInset(edge: .bottom, spacing: 0) {
                VStack(spacing: Space.xs) {
                    ProblemLine()
                    HomeBar()
                }
            }
            .navigationDestination(for: Route.self) { route in
                switch route {
                case .session(let ref):
                    SessionView(ref: ref).id(ref)
                case .machine(let id):
                    MachineView(machine: id)
                }
            }
        }
    }
}

/// The wordmark and the page's name, which scroll away with the page.
struct PageTitle: View {
    let title: String
    /// Less where the list around it already has a margin.
    var margin = Space.page

    var body: some View {
        VStack(alignment: .leading, spacing: Space.xs) {
            Wordmark()
            Text(title).font(Type.pageTitle).accessibilityAddTraits(.isHeader)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal, margin)
        .padding(.top, Space.xs)
    }
}

private struct HomeBar: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dynamicTypeSize) private var type

    var body: some View {
        HStack(spacing: Space.s) {
            HStack(spacing: 0) {
                tab(.machines, "Machines", "desktopcomputer")
                tab(.settings, "Settings", "slider.horizontal.3")
            }
            .padding(Space.xxs)
            .glassEffect(.regular, in: Capsule())

            Spacer(minLength: 0)

            if model.hasMachines {
                Button {
                    let only = model.machines.count == 1 ? model.machines.first?.machine.id : nil
                    model.newSession = NewSessionRequest(machine: only)
                } label: {
                    HStack(spacing: Space.xs) {
                        Image(systemName: "plus")
                        if !type.isAccessibilitySize { Text("New session").lineLimit(1) }
                    }
                    .padding(.horizontal, Space.xxs)
                    .frame(minWidth: 26)
                }
                .buttonStyle(CapsuleStyle(kind: .primary, height: 56, wide: false))
                .accessibilityLabel("New session")
                .accessibilityIdentifier("new-session")
            }
        }
        .dynamicTypeSize(...DynamicTypeSize.accessibility1)
        .padding(.horizontal, Space.m)
        .padding(.top, Space.xs)
        .padding(.bottom, Space.xxs)
        .background(
            LinearGradient(colors: [Color.ground.opacity(0), Color.ground], startPoint: .top, endPoint: .center)
                .ignoresSafeArea())
    }

    private func tab(_ tab: HomeTab, _ title: String, _ symbol: String) -> some View {
        let on = model.tab == tab
        return Button {
            model.tab = tab
        } label: {
            VStack(spacing: 2) {
                Image(systemName: symbol).font(.system(size: 17, weight: .medium)).frame(height: 20)
                // With very large text the words would be cut off.
                if !type.isAccessibilitySize { Text(title).font(.caption2.weight(.semibold)) }
            }
            .foregroundStyle(on ? Color.sageText : Color.inkSecond)
            .frame(width: 84, height: 50)
            .background(on ? Color.fillStrong : .clear, in: Capsule())
            .contentShape(Capsule())
        }
        .buttonStyle(PressStyle())
        .accessibilityLabel(title)
        .accessibilityAddTraits(on ? [.isSelected] : [])
        .accessibilityIdentifier("tab-\(title.lowercased())")
    }
}
