// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

// The first screen: my machines with what runs on each, and Settings. The bar at the bottom has a
// band of its own that the list fades into, so nothing is ever hidden behind it.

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
                .bottomBand()
            }
            .navigationDestination(for: Route.self) { route in
                switch route {
                case .session(let ref):
                    SessionView(ref: ref).id(ref)
                case .machine(let id):
                    MachineView(machine: id)
                case .account:
                    AccountView()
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
            // Gone within a few points of scrolling, so that no sliver of it stays under the clock.
            Wordmark()
                .visualEffect { mark, place in
                    let up = Space.xs - place.frame(in: .scrollView).minY
                    return mark.opacity(1 - min(max(up / Space.l, 0), 1))
                }
            Text(title).font(Type.pageTitle).accessibilityAddTraits(.isHeader)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal, margin)
        .padding(.top, Space.xs)
    }
}

private struct HomeBar: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        HStack(spacing: Space.s) {
            HStack(spacing: 0) {
                tab(.machines, "Machines", "desktopcomputer")
                tab(.settings, "Settings", "slider.horizontal.3")
            }
            .padding(Space.xxs)
            .glassEffect(.regular, in: Capsule())

            Spacer(minLength: 0)

            if model.hasMachines, model.tab == .machines {
                Button {
                    let there = model.machines.filter { !$0.gone }
                    model.newSession = NewSessionRequest(machine: there.count == 1 ? there.first?.machine.id : nil)
                } label: {
                    HStack(spacing: Space.xs) {
                        Image(systemName: "plus")
                        Text("New session").lineLimit(1)
                    }
                    .padding(.horizontal, Space.xxs)
                    .frame(minWidth: 26)
                    // Never cut: on a narrow phone the two tabs give way instead.
                    .fixedSize()
                }
                .buttonStyle(CapsuleStyle(kind: .primary, height: 56, wide: false))
                .accessibilityShowsLargeContentViewer()
                .accessibilityIdentifier("new-session")
            }
        }
        // Larger, the words don't fit side by side. A long press shows them large, as in the system's
        // own bars.
        .dynamicTypeSize(...DynamicTypeSize.large)
        .padding(.horizontal, Space.m)
        .padding(.bottom, Space.xxs)
    }

    private func tab(_ tab: HomeTab, _ title: String, _ symbol: String) -> some View {
        let on = model.tab == tab
        return Button {
            model.tab = tab
        } label: {
            VStack(spacing: 2) {
                Image(systemName: symbol).font(.system(size: 17, weight: .medium)).frame(height: 20)
                Text(title).font(.caption2.weight(.semibold))
            }
            .foregroundStyle(on ? Color.sageText : Color.inkSecond)
            .frame(minWidth: 64, maxWidth: 84, minHeight: 50, maxHeight: 50)
            .background(on ? Color.fillStrong : .clear, in: Capsule())
            .contentShape(Capsule())
        }
        .buttonStyle(PressStyle())
        .accessibilityLabel(title)
        .accessibilityShowsLargeContentViewer()
        .accessibilityAddTraits(on ? [.isSelected] : [])
        .accessibilityIdentifier("tab-\(title.lowercased())")
    }
}
