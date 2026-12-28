import FreesideCore
import SwiftUI

enum RemoteAccessMode: String, CaseIterable, Identifiable {
    case off
    case server
    case client

    var id: String { rawValue }

    var title: String {
        switch self {
        case .off: return "Aus"
        case .server: return "Server"
        case .client: return "Client"
        }
    }
}

struct RemoteAccessTabView: View {
    @EnvironmentObject private var localServer: LocalServerViewModel
    @EnvironmentObject private var viewModel: AppViewModel

    @State private var mode: RemoteAccessMode = .off
    @State private var showingConfig = false

    private var config: WireguardServerConfig? { localServer.wireguardConfig }

    private var endpoint: String {
        if let publicEndpoint = localServer.publicEndpoint {
            return publicEndpoint
        }
        if let effective = config?.effectiveEndpoint, !effective.isEmpty {
            return effective
        }
        return "–"
    }

    private var selectedClientProfile: ServerProfile? {
        guard let id = viewModel.wireguardClientProfileID else { return nil }
        return viewModel.profiles.first { $0.id == id && $0.usesWireguard }
    }

    private var isBusy: Bool { localServer.wireguardBusy }

    var body: some View {
        ScrollView {
            GlassEffectContainer(spacing: 16) {
                VStack(alignment: .leading, spacing: 16) {
                    if !localServer.canManage {
                        Label(
                            "Der lokale Server läuft unter einem anderen Benutzer und kann hier nicht verwaltet werden.",
                            systemImage: "person.crop.circle.badge.exclamationmark"
                        )
                        .padding(10)
                        .glassEffect(.regular, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    }
                    modePanel
                    switch mode {
                    case .server:
                        serverPanel
                        WireguardTabView(profile: localServer.isRunning && localServer.canManage
                            ? localServer.localServerProfile : nil)
                    case .client:
                        clientPanel
                    case .off:
                        EmptyView()
                    }
                }
                .frame(maxWidth: 900, alignment: .leading)
            }
            .padding()
        }
        .navigationTitle("Remote-Zugang")
        .task {
            await localServer.refresh()
            await localServer.refreshHelperTunnelStatus()
            syncMode()
            if mode == .server {
                await localServer.refreshPublicEndpoint()
            }
        }
        .task(id: localServer.isRunning) {
            await localServer.reloadWireguardConfig()
            syncMode()
            if mode == .server {
                await localServer.refreshPublicEndpoint()
            }
        }
        .onChange(of: localServer.wireguardConfig?.enabled) { _, _ in
            guard !isBusy else { return }
            syncMode()
        }
        .onChange(of: localServer.helperTunnel) { _, _ in
            guard !isBusy else { return }
            syncMode()
        }
        .onChange(of: localServer.clientModeActive) { _, _ in
            guard !isBusy else { return }
            syncMode()
        }
        .sheet(isPresented: $showingConfig) {
            if let config = localServer.wireguardConfig {
                RemoteAccessConfigDialog(config: config)
                    .environmentObject(localServer)
            }
        }
    }

    // MARK: - Mode

    private var modePanel: some View {
        GlassPanel(title: "Remote-Zugang") {
            HStack(spacing: 10) {
                Picker("Modus", selection: Binding(
                    get: { mode },
                    set: { setMode($0) }
                )) {
                    ForEach(RemoteAccessMode.allCases) { value in
                        Text(value.title).tag(value)
                    }
                }
                .pickerStyle(.segmented)
                .labelsHidden()
                .frame(maxWidth: 320)
                .disabled(
                    isBusy || !localServer.canManage || localServer.binary == nil
                )
                Spacer()
                if isBusy {
                    ProgressView()
                        .controlSize(.small)
                }
            }
            Text(modeDescription)
                .font(.caption)
                .foregroundStyle(.secondary)
            HStack(spacing: 8) {
                StatusBadge(
                    text: mode == .off ? "deaktiviert" : mode.title.lowercased(),
                    tone: mode == .off ? .neutral : .ok
                )
                if mode == .server, let config {
                    StatusBadge(
                        text: config.helperInstalled ? "WireGuard installiert" : "WireGuard nicht installiert",
                        tone: config.helperInstalled ? .ok : .warn
                    )
                    StatusBadge(
                        text: config.tunnelRunning ? "Tunnel läuft" : "Tunnel gestoppt",
                        tone: config.tunnelRunning ? .ok : .warn
                    )
                } else if mode == .client {
                    StatusBadge(
                        text: localServer.helperInstalled ? "WireGuard installiert" : "WireGuard nicht installiert",
                        tone: localServer.helperInstalled ? .ok : .warn
                    )
                    StatusBadge(
                        text: localServer.clientModeActive ? "Tunnel läuft" : "Tunnel gestoppt",
                        tone: localServer.clientModeActive ? .ok : .warn
                    )
                }
                Spacer()
            }
            if let error = localServer.wireguardError ?? localServer.clientTunnelError {
                Label(error, systemImage: "exclamationmark.triangle")
                    .foregroundStyle(.orange)
                    .textSelection(.enabled)
            }
            if let message = localServer.wireguardMessage ?? localServer.clientTunnelMessage {
                Label(message, systemImage: "checkmark.circle")
                    .foregroundStyle(.green)
                    .textSelection(.enabled)
            }
        }
    }

    private var modeDescription: String {
        switch mode {
        case .off:
            return "Kein WireGuard-Tunnel. Anbieter ohne WireGuard bleiben direkt erreichbar."
        case .server:
            return "Server-Modus: lokaler WireGuard-Listener und Peers verwalten (neue Clients). Beim Aktivieren wird bei Bedarf WireGuard installiert und der lokale Server gestartet."
        case .client:
            return "Client-Modus: genau ein WireGuard-Tunnel zu einem importierten Remote-Profil. Der lokale Server bietet dabei keinen WireGuard-Listener und keine Peer-Verwaltung."
        }
    }

    private func setMode(_ next: RemoteAccessMode) {
        guard !isBusy, next != mode else { return }
        mode = next
        Task {
            let ok = await applyMode(next)
            if !ok {
                syncMode()
            } else {
                syncMode()
            }
        }
    }

    private func applyMode(_ next: RemoteAccessMode) async -> Bool {
        switch next {
        case .off:
            if localServer.clientModeActive || localServer.helperTunnel?.mode == "client" {
                return await localServer.deactivateClientMode()
            }
            return await localServer.deactivateServerMode()
        case .server:
            return await localServer.activateServerMode()
        case .client:
            return await activateSelectedClient()
        }
    }

    private func activateSelectedClient() async -> Bool {
        guard let profile = selectedClientProfile else {
            localServer.clientTunnelError = "Kein WireGuard-Profil ausgewählt. Zuerst einen Anbieter mit WireGuard-JSON hinzufügen."
            return false
        }
        do {
            let tunnel = try viewModel.loadWireguardTunnelProfile(for: profile.id)
            let request = try tunnel.clientTunnelRequest(profileID: profile.id)
            return await localServer.activateClientMode(profileID: profile.id, request: request)
        } catch {
            localServer.clientTunnelError = error.localizedDescription
            return false
        }
    }

    private func syncMode() {
        if localServer.clientModeActive {
            mode = .client
        } else if localServer.wireguardConfig?.enabled == true
            || (localServer.helperTunnel?.mode == "server" && localServer.helperTunnel?.running == true)
        {
            mode = .server
        } else {
            mode = .off
        }
    }

    // MARK: - Server

    private var serverPanel: some View {
        GlassPanel(title: "Server") {
            HStack(spacing: 12) {
                Text("Endpoint: \(endpoint)")
                    .font(.callout.monospaced())
                    .textSelection(.enabled)
                Spacer()
                Button {
                    Task { await localServer.refreshPublicEndpoint() }
                } label: {
                    Label("IP aktualisieren", systemImage: "arrow.clockwise")
                }
                .buttonStyle(.glass)
                .disabled(
                    isBusy || localServer.publicIPBusy || !localServer.canManage
                        || !localServer.isRunning
                )
                Button {
                    showingConfig = true
                } label: {
                    Label("Konfiguration bearbeiten", systemImage: "gearshape")
                }
                .buttonStyle(.glass)
                .disabled(
                    isBusy || !localServer.canManage
                        || localServer.wireguardConfig == nil
                )
            }
            if let error = localServer.publicIPError, !error.isEmpty {
                Label(error, systemImage: "exclamationmark.triangle")
                    .font(.caption)
                    .foregroundStyle(.orange)
                    .textSelection(.enabled)
            }
            if let tunnelError = config?.helperError, !tunnelError.isEmpty {
                VStack(alignment: .leading, spacing: 3) {
                    Label("Tunnel konnte nicht gestartet werden", systemImage: "exclamationmark.triangle.fill")
                        .foregroundStyle(.orange)
                        .font(.callout.weight(.semibold))
                    Text(tunnelError)
                        .font(.caption.monospaced())
                        .foregroundStyle(.orange)
                        .textSelection(.enabled)
                }
                .padding(8)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(.orange.opacity(0.12), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
            }
            Text("Peer-Konfigurationen werden als JSON kopiert und beim Hinzufügen eines Remote-Anbieters importiert.")
                .font(.caption)
                .foregroundStyle(.secondary)
        }
    }

    // MARK: - Client

    private var clientPanel: some View {
        GlassPanel(title: "WireGuard-Client") {
            if viewModel.wireguardProfiles.isEmpty {
                Text("Noch kein WireGuard-Profil vorhanden. Bei „Anbieter hinzufügen“ die Option „Über WireGuard erreichbar“ aktivieren und das JSON aus dem Server-Peer einfügen.")
                    .font(.callout)
                    .foregroundStyle(.secondary)
            } else if let selected = viewModel.wireguardClientProfileID,
                      viewModel.wireguardProfiles.contains(where: { $0.id == selected }) {
                Picker("Client-Profil", selection: Binding(
                    get: { selected },
                    set: { setClientProfile($0) }
                )) {
                    ForEach(viewModel.wireguardProfiles) { profile in
                        Text(profile.name).tag(profile.id)
                    }
                }
                .disabled(isBusy)
                if let profile = selectedClientProfile, let info = profile.wireguard {
                    VStack(alignment: .leading, spacing: 3) {
                        Text("Endpoint: \(info.endpoint)")
                        Text("Peer-Adresse: \(info.peerAddress)")
                        Text("AllowedIPs: \(info.allowedIps.joined(separator: ", "))")
                        Text("Server-URL: \(info.apiBaseURL)")
                    }
                    .font(.caption.monospaced())
                    .textSelection(.enabled)
                    if localServer.clientModeActive && localServer.activeClientProfileID == profile.id {
                        Label("Tunnel zu \(profile.name) ist aktiv.", systemImage: "checkmark.circle")
                            .font(.caption)
                            .foregroundStyle(.green)
                    }
                }
            } else {
                Text("Kein WireGuard-Profil ausgewählt.")
                    .font(.callout)
                    .foregroundStyle(.secondary)
            }
            Text("Ein Wechsel des Client-Profils oder des Modus beendet den bisherigen Tunnel. Der Tunnel bleibt aktiv, bis der Modus gewechselt oder auf „Aus“ gestellt wird.")
                .font(.caption)
                .foregroundStyle(.secondary)
        }
    }

    private func setClientProfile(_ id: UUID) {
        viewModel.selectWireguardClientProfile(id)
        guard mode == .client else { return }
        Task {
            let ok = await activateSelectedClient()
            if !ok { syncMode() }
        }
    }
}

struct RemoteAccessConfigDialog: View {
    @Environment(\.dismiss) private var dismiss
    @EnvironmentObject private var localServer: LocalServerViewModel

    private let originalEndpoint: String?

    @State private var bind: String
    @State private var port: String
    @State private var allowedCidrs: String
    @State private var interface: String
    @State private var listenPort: String
    @State private var serverAddress: String
    @State private var formError: String?
    @State private var isSaving = false

    init(config: WireguardServerConfig) {
        originalEndpoint = config.endpoint
        _bind = State(initialValue: config.bind)
        _port = State(initialValue: String(config.port))
        _allowedCidrs = State(initialValue: config.allowedCidrs.joined(separator: ", "))
        _interface = State(initialValue: config.interface)
        _listenPort = State(initialValue: String(config.listenPort))
        _serverAddress = State(initialValue: config.serverAddress)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("WireGuard-Konfiguration")
                .font(.headline)
            HStack(spacing: 12) {
                field("UDP-Port", text: $listenPort, prompt: "51820")
                field("Listener-Port im Tunnel", text: $port, prompt: "8080")
            }
            HStack(spacing: 12) {
                field("Tunnel-Interface", text: $interface, prompt: "utun7")
                field("Server-Adresse", text: $serverAddress, prompt: "10.77.0.1/24")
            }
            field("Listener-Bind", text: $bind, prompt: "0.0.0.0")
            field("Erlaubte Quellnetze (kommagetrennt)", text: $allowedCidrs, prompt: "10.77.0.0/24")
            if let formError {
                Label(formError, systemImage: "exclamationmark.triangle")
                    .foregroundStyle(.orange)
                    .textSelection(.enabled)
            }
            Text("Änderungen an Server-Adresse oder Subnetz machen bestehende Peer-Profile ungültig. Speichern startet den lokalen Server neu.")
                .font(.caption)
                .foregroundStyle(.secondary)
            if !localServer.isRunning {
                Label("Zum Speichern muss der lokale Server laufen.", systemImage: "info.circle")
                    .font(.caption)
                    .foregroundStyle(.orange)
            }
            Divider()
            HStack(spacing: 8) {
                Button("Zurücksetzen") {
                    reset()
                }
                .buttonStyle(.glass)
                .disabled(isSaving || localServer.wireguardBusy)
                Spacer()
                Button("Abbrechen") {
                    dismiss()
                }
                .buttonStyle(.glass)
                .keyboardShortcut(.cancelAction)
                .disabled(isSaving)
                Button("Speichern") {
                    Task { await save() }
                }
                .buttonStyle(.glassProminent)
                .keyboardShortcut(.defaultAction)
                .disabled(
                    isSaving || localServer.wireguardBusy || !localServer.canManage
                        || !localServer.isRunning
                )
            }
        }
        .padding(20)
        .frame(width: 560)
    }

    private func field(_ label: String, text: Binding<String>, prompt: String) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(label)
                .font(.caption.weight(.semibold))
                .foregroundStyle(.secondary)
            TextField(prompt, text: text)
                .textFieldStyle(.roundedBorder)
                .autocorrectionDisabled()
        }
    }

    private func reset() {
        guard let config = localServer.wireguardConfig else { return }
        bind = config.bind
        port = String(config.port)
        allowedCidrs = config.allowedCidrs.joined(separator: ", ")
        interface = config.interface
        listenPort = String(config.listenPort)
        serverAddress = config.serverAddress
        formError = nil
    }

    private func save() async {
        formError = nil
        guard let numericPort = Int(port), let numericListen = Int(listenPort) else {
            formError = "Ports müssen Zahlen sein."
            return
        }
        let cidrs = allowedCidrs
            .split(whereSeparator: { $0 == "," || $0 == "\n" })
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
            .filter { !$0.isEmpty }
        let update = WireguardConfigUpdate(
            enabled: localServer.wireguardConfig?.enabled ?? false,
            bind: bind.trimmingCharacters(in: .whitespacesAndNewlines),
            port: numericPort,
            allowedCidrs: cidrs,
            interface: interface.trimmingCharacters(in: .whitespacesAndNewlines),
            listenPort: numericListen,
            serverAddress: serverAddress.trimmingCharacters(in: .whitespacesAndNewlines),
            endpoint: originalEndpoint,
            presharedKey: localServer.wireguardConfig?.presharedKey ?? true,
            wireguardAdminEnabled: localServer.wireguardConfig?.wireguardAdminEnabled ?? true
        )
        isSaving = true
        defer { isSaving = false }
        if await localServer.saveWireguardConfig(update) {
            dismiss()
        } else if let error = localServer.wireguardError {
            formError = error
        }
    }
}
