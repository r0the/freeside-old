import FreesideCore
import SwiftUI

enum SidebarSelection: Hashable {
    case server
    case models
    case localActivity
    case remoteModels
    case remoteActivity
    case remoteAccess
    case ddns
}

struct ContentView: View {
    @EnvironmentObject private var viewModel: AppViewModel
    @EnvironmentObject private var localServer: LocalServerViewModel
    @State private var selection: SidebarSelection? = .server

    var body: some View {
        NavigationSplitView {
            sidebar
                .navigationSplitViewColumnWidth(min: 240, ideal: 280, max: 360)
        } detail: {
            switch selection {
            case .server:
                LocalServerView()
            case .models:
                ModelsView(kind: .local)
            case .localActivity:
                if localProfile != nil {
                    DashboardView()
                } else {
                    ContentUnavailableView("Lokaler Anbieter nicht gefunden", systemImage: "questionmark.circle")
                }
            case .remoteModels:
                if viewModel.remoteProfile != nil {
                    RemoteModelsTabView()
                } else {
                    ContentUnavailableView("Remote-Anbieter nicht gefunden", systemImage: "questionmark.circle")
                }
            case .remoteActivity:
                if viewModel.remoteProfile != nil {
                    DashboardView()
                } else {
                    ContentUnavailableView("Remote-Anbieter nicht gefunden", systemImage: "questionmark.circle")
                }
            case .remoteAccess:
                RemoteAccessTabView()
            case .ddns:
                DdnsView()
            case nil:
                ContentUnavailableView("Wähle einen Eintrag", systemImage: "sidebar.left")
            }
        }
        .onChange(of: selection) { _, newValue in
            switch newValue {
            case .localActivity:
                if let id = localProfile?.id {
                    viewModel.selectProfile(id)
                }
            case .remoteModels, .remoteActivity:
                if let id = viewModel.remoteProfile?.id {
                    viewModel.selectProfile(id)
                }
            default:
                break
            }
        }
    }

    private var localProfile: ServerProfile? {
        viewModel.profiles.first { $0.kind == .local }
    }

    private var sidebar: some View {
        VStack(spacing: 0) {
            ScrollView {
                VStack(alignment: .leading, spacing: 8) {
                    sidebarHeader("Lokal", count: nil)
                    SidebarServerRow(
                        isInstalled: localServer.isInstalled,
                        isRunning: localServer.isRunning,
                        foreignUser: localServer.foreignServer?.user
                    )
                    .padding(.horizontal, 10)
                    .padding(.vertical, 6)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(
                        selection == .server ? Color.accentColor.opacity(0.16) : Color.clear,
                        in: RoundedRectangle(cornerRadius: 10, style: .continuous)
                    )
                    .contentShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
                    .onTapGesture { selection = .server }

                    SidebarModelsRow(
                        isRunning: localServer.isRunning,
                        catalog: localServer.modelCatalog
                    )
                    .padding(.horizontal, 10)
                    .padding(.vertical, 6)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(
                        selection == .models ? Color.accentColor.opacity(0.16) : Color.clear,
                        in: RoundedRectangle(cornerRadius: 10, style: .continuous)
                    )
                    .contentShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
                    .onTapGesture { selection = .models }

                    SidebarActivityRow(
                        profileName: localProfile?.name ?? "Nicht verfügbar",
                        isOnline: localProfile != nil
                            && viewModel.selectedProfileID == localProfile?.id
                            && viewModel.connectionState == .online
                    )
                    .padding(.horizontal, 10)
                    .padding(.vertical, 6)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(
                        selection == .localActivity ? Color.accentColor.opacity(0.16) : Color.clear,
                        in: RoundedRectangle(cornerRadius: 10, style: .continuous)
                    )
                    .contentShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
                    .onTapGesture { selection = .localActivity }

                    SidebarRemoteAccessRow(
                        isRunning: localServer.isRunning,
                        config: localServer.wireguardConfig
                    )
                    .padding(.horizontal, 10)
                    .padding(.vertical, 6)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(
                        selection == .remoteAccess ? Color.accentColor.opacity(0.16) : Color.clear,
                        in: RoundedRectangle(cornerRadius: 10, style: .continuous)
                    )
                    .contentShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
                    .onTapGesture { selection = .remoteAccess }

                    SidebarDdnsRow(
                        isRunning: localServer.isRunning,
                        info: localServer.ddnsInfo,
                        status: localServer.ddnsStatus
                    )
                    .padding(.horizontal, 10)
                    .padding(.vertical, 6)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(
                        selection == .ddns ? Color.accentColor.opacity(0.16) : Color.clear,
                        in: RoundedRectangle(cornerRadius: 10, style: .continuous)
                    )
                    .contentShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
                    .onTapGesture { selection = .ddns }

                    sidebarHeader("Remote", count: nil)
                        .padding(.top, 6)

                    SidebarModelsRow(
                        isRunning: viewModel.remoteModelCatalogIsRunning,
                        catalog: viewModel.remoteModelCatalog
                    )
                    .padding(.horizontal, 10)
                    .padding(.vertical, 6)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(
                        selection == .remoteModels ? Color.accentColor.opacity(0.16) : Color.clear,
                        in: RoundedRectangle(cornerRadius: 10, style: .continuous)
                    )
                    .contentShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
                    .onTapGesture { selection = .remoteModels }

                    SidebarActivityRow(
                        profileName: viewModel.remoteProfile?.name ?? "Nicht verfügbar",
                        isOnline: viewModel.remoteProfile != nil
                            && viewModel.selectedProfileID == viewModel.remoteProfile?.id
                            && viewModel.connectionState == .online
                    )
                    .padding(.horizontal, 10)
                    .padding(.vertical, 6)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(
                        selection == .remoteActivity ? Color.accentColor.opacity(0.16) : Color.clear,
                        in: RoundedRectangle(cornerRadius: 10, style: .continuous)
                    )
                    .contentShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
                    .onTapGesture { selection = .remoteActivity }
                }
                .padding(.horizontal, 12)
                .padding(.vertical, 8)
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            .scrollIndicators(.hidden)
        }
        .navigationTitle("Freeside")
    }

    private func sidebarHeader(_ title: String, count: Int?) -> some View {
        HStack {
            Text(title)
                .font(.caption.weight(.semibold))
                .foregroundStyle(.secondary)
                .textCase(.uppercase)
                .kerning(0.4)
            Spacer()
            if let count {
                Text("\(count)")
                    .font(.caption2.monospacedDigit())
                    .foregroundStyle(.tertiary)
            }
        }
        .padding(.horizontal, 4)
    }
}

private struct SidebarIcon: View {
    let systemImage: String
    let tint: Color

    var body: some View {
        Image(systemName: systemImage)
            .font(.system(size: 13, weight: .semibold))
            .foregroundStyle(tint)
            .frame(width: 30, height: 30)
            .background(tint.opacity(0.14), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
    }
}

private struct SidebarServerRow: View {
    let isInstalled: Bool
    let isRunning: Bool
    let foreignUser: String?

    private var subtitle: String {
        if let foreignUser { return "Läuft unter \(foreignUser)" }
        if isRunning { return "Gestartet" }
        return isInstalled ? "Gestoppt" : "Nicht installiert"
    }

    private var statusColor: Color {
        if isRunning || foreignUser != nil { return .green }
        return isInstalled ? .orange : .secondary
    }

    var body: some View {
        HStack(spacing: 10) {
            SidebarIcon(systemImage: "server.rack", tint: .indigo)
            VStack(alignment: .leading, spacing: 1) {
                Text("Server")
                    .font(.callout.weight(.medium))
                    .lineLimit(1)
                Text(subtitle)
                    .font(.caption2)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
            }
            Spacer(minLength: 4)
            Circle()
                .fill(statusColor)
                .frame(width: 7, height: 7)
                .accessibilityLabel(subtitle)
        }
        .padding(.vertical, 2)
        .contentShape(Rectangle())
    }
}

private struct SidebarModelsRow: View {
    let isRunning: Bool
    let catalog: ModelCatalog?

    private var subtitle: String {
        guard isRunning else { return "Server nicht gestartet" }
        guard let catalog else { return "Nicht geladen" }
        let count = catalog.models.count
        return count == 1 ? "1 Modell" : "\(count) Modelle"
    }

    private var statusColor: Color {
        guard isRunning else { return .secondary }
        guard let catalog else { return .secondary }
        return catalog.models.isEmpty ? .orange : .green
    }

    var body: some View {
        HStack(spacing: 10) {
            SidebarIcon(systemImage: "square.stack.3d.up", tint: .purple)
            VStack(alignment: .leading, spacing: 1) {
                Text("Modelle")
                    .font(.callout.weight(.medium))
                    .lineLimit(1)
                Text(subtitle)
                    .font(.caption2)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
            }
            Spacer(minLength: 4)
            Circle()
                .fill(statusColor)
                .frame(width: 7, height: 7)
                .accessibilityLabel(subtitle)
        }
        .padding(.vertical, 2)
        .contentShape(Rectangle())
    }
}

private struct SidebarActivityRow: View {
    let profileName: String
    let isOnline: Bool

    var body: some View {
        HStack(spacing: 10) {
            SidebarIcon(systemImage: "waveform.path.ecg", tint: .green)
            VStack(alignment: .leading, spacing: 1) {
                Text("Aktivität")
                    .font(.callout.weight(.medium))
                    .lineLimit(1)
                Text(profileName)
                    .font(.caption2)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
            }
            Spacer(minLength: 4)
            Circle()
                .fill(isOnline ? .green : .secondary)
                .frame(width: 7, height: 7)
                .accessibilityLabel(isOnline ? "Verbunden" : "Getrennt")
        }
        .padding(.vertical, 2)
        .contentShape(Rectangle())
    }
}

private struct SidebarRemoteAccessRow: View {
    let isRunning: Bool
    let config: WireguardServerConfig?

    private var subtitle: String {
        guard isRunning else { return "Server nicht gestartet" }
        guard config?.enabled == true else { return "Deaktiviert" }
        return config?.tunnelRunning == true ? "Aktiv" : "Tunnel gestoppt"
    }

    private var statusColor: Color {
        guard isRunning, config?.enabled == true else { return .secondary }
        return config?.tunnelRunning == true ? .green : .orange
    }

    var body: some View {
        HStack(spacing: 10) {
            SidebarIcon(systemImage: "lock.shield", tint: .teal)
            VStack(alignment: .leading, spacing: 1) {
                Text("Remote-Zugang")
                    .font(.callout.weight(.medium))
                    .lineLimit(1)
                Text(subtitle)
                    .font(.caption2)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
            }
            Spacer(minLength: 4)
            Circle()
                .fill(statusColor)
                .frame(width: 7, height: 7)
                .accessibilityLabel(subtitle)
        }
        .padding(.vertical, 2)
        .contentShape(Rectangle())
    }
}

private struct SidebarDdnsRow: View {
    let isRunning: Bool
    let info: DdnsInfo?
    let status: DdnsStatus?

    private var enabled: Bool? {
        status?.enabled ?? info?.enabled
    }

    private var subtitle: String {
        guard isRunning else { return "Server nicht gestartet" }
        guard let enabled else { return "Nicht geladen" }
        guard enabled else { return "Deaktiviert" }
        if status?.lastResult == "error" { return "Fehler" }
        return status?.lastResult == "idle" ? "Bereit" : "Aktiv"
    }

    private var statusColor: Color {
        guard isRunning, enabled == true else { return .secondary }
        return status?.lastResult == "error" ? .orange : .green
    }

    var body: some View {
        HStack(spacing: 10) {
            SidebarIcon(systemImage: "network", tint: .orange)
            VStack(alignment: .leading, spacing: 1) {
                Text("DynDNS")
                    .font(.callout.weight(.medium))
                    .lineLimit(1)
                Text(subtitle)
                    .font(.caption2)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
            }
            Spacer(minLength: 4)
            Circle()
                .fill(statusColor)
                .frame(width: 7, height: 7)
                .accessibilityLabel(subtitle)
        }
        .padding(.vertical, 2)
        .contentShape(Rectangle())
    }
}

struct DashboardView: View {
    @EnvironmentObject private var viewModel: AppViewModel
    @EnvironmentObject private var localServer: LocalServerViewModel

    var body: some View {
        TabView {
            activityTab
                .tabItem { Label("Aktivität", systemImage: "waveform.path.ecg") }
            DependenciesTabView()
                .tabItem { Label("Abhängigkeiten", systemImage: "shippingbox") }
        }
        .navigationTitle(viewModel.selectedProfile?.name ?? "Freeside")
    }

    private var activityTab: some View {
        ScrollView {
            GlassEffectContainer(spacing: 16) {
                VStack(alignment: .leading, spacing: 16) {
                    header
                    ServerStatusSections(
                        status: viewModel.status,
                        error: viewModel.errorMessage,
                        statsRange: viewModel.statsRange,
                        onSelectRange: { viewModel.selectRange($0) },
                        splashLines: viewModel.splashLines,
                        splashDroppedLines: viewModel.splashDroppedLines
                    )
                }
                .frame(maxWidth: 900, alignment: .leading)
            }
            .padding()
        }
    }

    private var header: some View {
        HStack(spacing: 8) {
            Circle()
                .fill(viewModel.connectionState == .online ? .green : .gray)
                .frame(width: 10, height: 10)
            Text(viewModel.connectionState == .online ? "Verbunden" : "Getrennt")
            if let profile = viewModel.selectedProfile {
                Text(profile.baseURL).font(.caption.monospaced()).foregroundStyle(.secondary)
                    .lineLimit(1).truncationMode(.middle)
                if profile.usesWireguard {
                    let active = localServer.clientModeActive
                        && localServer.activeClientProfileID == profile.id
                    StatusBadge(
                        text: active ? "WireGuard aktiv" : "WireGuard getrennt",
                        tone: active ? .ok : .warn
                    )
                }
            }
            Spacer()
            if let updated = viewModel.statusUpdatedAt {
                Text("Aktualisiert \(formatClock(updated))").font(.caption).foregroundStyle(.secondary)
            }
            if let version = viewModel.health?.version ?? viewModel.status?.proxy.version {
                Text("v\(version)").font(.caption).foregroundStyle(.secondary)
            }
        }
    }
}
