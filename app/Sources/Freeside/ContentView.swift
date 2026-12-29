import FreesideCore
import SwiftUI

enum SidebarSelection: Hashable {
    case server
    case models
    case localActivity
    case remoteAccess
    case ddns
    case profile(UUID)
}

struct ContentView: View {
    @EnvironmentObject private var viewModel: AppViewModel
    @EnvironmentObject private var localServer: LocalServerViewModel
    @State private var selection: SidebarSelection? = .server
    @State private var showingAddProfile = false
    @State private var deletingProfile: ServerProfile?

    var body: some View {
        NavigationSplitView {
            sidebar
                .navigationSplitViewColumnWidth(min: 240, ideal: 280, max: 360)
        } detail: {
            switch selection {
            case .server:
                LocalServerView()
            case .models:
                ModelsView()
            case .localActivity:
                if viewModel.profiles.contains(where: { $0.kind == .local }) {
                    DashboardView(includesModels: false)
                } else {
                    ContentUnavailableView("Lokaler Anbieter nicht gefunden", systemImage: "questionmark.circle")
                }
            case .remoteAccess:
                RemoteAccessTabView()
            case .ddns:
                DdnsView()
            case .profile(let id):
                if viewModel.profiles.contains(where: { $0.id == id && $0.kind == .remote }) {
                    DashboardView(includesModels: true)
                        .id(id)
                } else {
                    ContentUnavailableView("Remote-Anbieter nicht gefunden", systemImage: "questionmark.circle")
                }
            case nil:
                ContentUnavailableView("Wähle einen Eintrag", systemImage: "sidebar.left")
            }
        }
        .sheet(isPresented: $showingAddProfile) {
            AddProfileView { name, baseURL, tunnelProfile, managementToken in
                if viewModel.addProfile(
                    name: name, baseURL: baseURL, tunnelProfile: tunnelProfile,
                    managementToken: managementToken
                ) {
                    showingAddProfile = false
                    if let id = viewModel.selectedProfileID {
                        selection = .profile(id)
                    }
                    return nil
                }
                return viewModel.profileError ?? "Anbieter konnte nicht gespeichert werden."
            }
        }
        .alert(
            "Anbieter löschen?",
            isPresented: Binding(
                get: { deletingProfile != nil },
                set: { if !$0 { deletingProfile = nil } }
            ),
            presenting: deletingProfile
        ) { profile in
            Button("Löschen", role: .destructive) {
                let wasSelected = selection == .profile(profile.id)
                viewModel.deleteProfile(profile.id)
                if wasSelected {
                    if let next = viewModel.selectedProfile {
                        if next.kind == .local {
                            selection = .localActivity
                        } else {
                            selection = .profile(next.id)
                        }
                    } else {
                        selection = .server
                    }
                }
                deletingProfile = nil
            }
            Button("Abbrechen", role: .cancel) { deletingProfile = nil }
        } message: { profile in
            Text("\(profile.name) (\(profile.baseURL)) wird aus der Liste entfernt.")
        }
        .onChange(of: selection) { _, newValue in
            switch newValue {
            case .profile(let id):
                if viewModel.profiles.contains(where: { $0.id == id && $0.kind == .remote }) {
                    viewModel.selectProfile(id)
                }
            case .localActivity:
                if let id = localProfile?.id {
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

    private var remoteProfiles: [ServerProfile] {
        viewModel.profiles.filter { $0.kind == .remote }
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

                    sidebarHeader("Remote", count: remoteProfiles.count)
                        .padding(.top, 6)

                    ForEach(remoteProfiles) { profile in
                        SidebarProfileRow(
                            profile: profile,
                            isSelected: selection == .profile(profile.id),
                            isOnline: viewModel.selectedProfileID == profile.id
                                && viewModel.connectionState == .online,
                            onDelete: { deletingProfile = profile }
                        )
                        .padding(.horizontal, 10)
                        .padding(.vertical, 6)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(
                            selection == .profile(profile.id) ? Color.accentColor.opacity(0.16) : Color.clear,
                            in: RoundedRectangle(cornerRadius: 10, style: .continuous)
                        )
                        .contentShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
                        .onTapGesture { selection = .profile(profile.id) }
                        .contextMenu {
                            Button("Löschen", systemImage: "trash", role: .destructive) {
                                deletingProfile = profile
                            }
                        }
                    }
                }
                .padding(.horizontal, 12)
                .padding(.vertical, 8)
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            .scrollIndicators(.hidden)

            Divider()
            Button {
                showingAddProfile = true
            } label: {
                Label("Remote-Anbieter hinzufügen", systemImage: "plus")
                    .font(.callout.weight(.medium))
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 6)
            }
            .buttonStyle(.glass)
            .accessibilityLabel("Remote-Anbieter hinzufügen")
            .padding(10)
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

private struct SidebarProfileRow: View {
    let profile: ServerProfile
    let isSelected: Bool
    let isOnline: Bool
    let onDelete: () -> Void
    @State private var isHovering = false

    private var tint: Color {
        profile.kind == .local ? .blue : .purple
    }

    private var icon: String {
        profile.kind == .local ? "desktopcomputer" : "globe"
    }

    var body: some View {
        HStack(spacing: 10) {
            SidebarIcon(systemImage: icon, tint: tint)
            VStack(alignment: .leading, spacing: 1) {
                Text(profile.name)
                    .font(.callout.weight(.medium))
                    .lineLimit(1)
            }
            Spacer(minLength: 4)
            if isOnline {
                Circle()
                    .fill(.green)
                    .frame(width: 7, height: 7)
                    .accessibilityLabel("Verbunden")
            }
            if isHovering || isSelected {
                Button(action: onDelete) {
                    Image(systemName: "trash")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .frame(width: 22, height: 22)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .help("Anbieter löschen")
                .accessibilityLabel("\(profile.name) löschen")
                .transition(.opacity)
            }
        }
        .padding(.vertical, 2)
        .contentShape(Rectangle())
        .onHover { hovering in
            withAnimation(.easeInOut(duration: 0.12)) {
                isHovering = hovering
            }
        }
    }
}

struct DashboardView: View {
    @EnvironmentObject private var viewModel: AppViewModel
    @EnvironmentObject private var localServer: LocalServerViewModel

    let includesModels: Bool

    var body: some View {
        TabView {
            if includesModels {
                RemoteModelsTabView()
                    .tabItem { Label("Modelle", systemImage: "square.stack.3d.up") }
            }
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

struct AddProfileView: View {
    @Environment(\.dismiss) private var dismiss
    @State private var name = ""
    @State private var baseURL = ""
    @State private var wireguardEnabled = false
    @State private var wireguardJSON = ""
    @State private var managementToken = ""
    @State private var parsedTunnel: TunnelProfile?
    @State private var wireguardError: String?
    @State private var formError: String?
    let onAdd: (String, String, TunnelProfile?, String?) -> String?

    private var canAdd: Bool {
        let hasName = !name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        if wireguardEnabled {
            return hasName && parsedTunnel != nil
        }
        return hasName && !baseURL.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Anbieter hinzufügen")
                .font(.headline)
            TextField("Name", text: $name)
                .textFieldStyle(.roundedBorder)
            Toggle("Über WireGuard erreichbar", isOn: $wireguardEnabled)
                .toggleStyle(.switch)
            if wireguardEnabled {
                Text("WireGuard-JSON des Server-Peers einfügen. Die Basis-URL wird aus dem Profil übernommen.")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                TextEditor(text: $wireguardJSON)
                    .font(.caption.monospaced())
                    .frame(height: 140)
                    .overlay(
                        RoundedRectangle(cornerRadius: 6)
                            .strokeBorder(.secondary.opacity(0.3))
                    )
                    .onChange(of: wireguardJSON) { _, newValue in
                        parseWireguardJSON(newValue)
                    }
                if let parsedTunnel, let summary = parsedTunnel.summary {
                    VStack(alignment: .leading, spacing: 3) {
                        Label("Profil übernommen", systemImage: "checkmark.circle")
                            .font(.callout.weight(.medium))
                            .foregroundStyle(.green)
                        Text("Endpoint: \(summary.endpoint)")
                        Text("Peer-Adresse: \(summary.peerAddress)")
                        Text("AllowedIPs: \(summary.allowedIps.joined(separator: ", "))")
                        Text("Server-URL: \(summary.apiBaseURL)")
                    }
                    .font(.caption.monospaced())
                    .textSelection(.enabled)
                }
                if let wireguardError {
                    Label(wireguardError, systemImage: "exclamationmark.triangle")
                        .font(.caption)
                        .foregroundStyle(.orange)
                        .textSelection(.enabled)
                }
                Text("Das Profil wird erst nach Auswahl des Client-Modus im Bereich Remote-Zugang aktiv.")
                    .font(.caption2)
                    .foregroundStyle(.secondary)
            } else {
                TextField("Basis-URL", text: $baseURL)
                    .textFieldStyle(.roundedBorder)
                    .autocorrectionDisabled()
            }
            SecureField("Management-Token (optional)", text: $managementToken)
                .textFieldStyle(.roundedBorder)
            Text("Für die Modellverwaltung erforderlich. Wird nur in der Keychain gespeichert.")
                .font(.caption2)
                .foregroundStyle(.secondary)
            if let formError {
                Label(formError, systemImage: "exclamationmark.triangle")
                    .font(.caption)
                    .foregroundStyle(.orange)
                    .textSelection(.enabled)
            }
            Divider()
            HStack {
                Button("Abbrechen") { dismiss() }
                    .buttonStyle(.glass)
                    .keyboardShortcut(.cancelAction)
                Spacer()
                Button("Hinzufügen") {
                    formError = nil
                    if let error = onAdd(
                        name,
                        wireguardEnabled ? (parsedTunnel?.summary?.apiBaseURL ?? "") : baseURL,
                        wireguardEnabled ? parsedTunnel : nil,
                        managementToken.isEmpty ? nil : managementToken
                    ) {
                        formError = error
                    } else {
                        dismiss()
                    }
                }
                .buttonStyle(.glassProminent)
                .keyboardShortcut(.defaultAction)
                .disabled(!canAdd)
            }
        }
        .padding()
        .frame(width: 460)
    }

    private func parseWireguardJSON(_ text: String) {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return }
        do {
            let profile = try TunnelProfile.decode(fromJSON: trimmed)
            parsedTunnel = profile
            wireguardError = nil
            if let base = profile.summary?.apiBaseURL {
                baseURL = base
            }
            // Clear the field after parsing so raw keys are not left visible.
            wireguardJSON = ""
        } catch {
            parsedTunnel = nil
            wireguardError = error.localizedDescription
        }
    }
}
