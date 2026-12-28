import FreesideCore
import SwiftUI

struct RemoteAccessTabView: View {
    @EnvironmentObject private var localServer: LocalServerViewModel

    @State private var toggleEnabled = false
    @State private var showingConfig = false

    private var config: WireguardServerConfig? { localServer.wireguardConfig }

    private var serverURL: String {
        let address = config?.serverAddress ?? "10.77.0.1/24"
        let port = config?.port ?? 8080
        let host = address.split(separator: "/").first.map(String.init) ?? address
        return "http://\(host):\(port)"
    }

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
                    togglePanel
                    WireguardTabView(profile: localServer.isRunning && localServer.canManage
                        ? localServer.localServerProfile : nil)
                }
                .frame(maxWidth: 900, alignment: .leading)
            }
            .padding()
        }
        .navigationTitle("Remote-Zugang")
        .task {
            await localServer.refresh()
            syncToggle()
        }
        .task(id: localServer.isRunning) {
            await localServer.reloadWireguardConfig()
            syncToggle()
        }
        .onChange(of: localServer.wireguardConfig?.enabled) { _, newValue in
            guard !localServer.wireguardBusy else { return }
            toggleEnabled = newValue ?? false
        }
        .sheet(isPresented: $showingConfig) {
            if let config = localServer.wireguardConfig {
                RemoteAccessConfigDialog(config: config)
                    .environmentObject(localServer)
            }
        }
    }

    private var togglePanel: some View {
        GlassPanel(title: "Remote-Zugang") {
            HStack(spacing: 10) {
                Toggle("Remote-Zugang aktivieren", isOn: Binding(
                    get: { toggleEnabled },
                    set: { setRemoteAccess($0) }
                ))
                .toggleStyle(.switch)
                .font(.headline)
                .disabled(
                    localServer.wireguardBusy || !localServer.canManage || localServer.binary == nil
                )
                Spacer()
                if localServer.wireguardBusy {
                    ProgressView()
                        .controlSize(.small)
                }
            }
            Text(
                "Aktivieren installiert bei Bedarf WireGuard, startet den lokalen Server und richtet den Tunnel mit der Standardkonfiguration ein. Deaktivieren stoppt den Tunnel."
            )
            .font(.caption)
            .foregroundStyle(.secondary)
            HStack(spacing: 8) {
                StatusBadge(
                    text: config?.enabled == true ? "aktiv" : "deaktiviert",
                    tone: config?.enabled == true ? .ok : .neutral
                )
                if let config {
                    StatusBadge(
                        text: config.helperInstalled ? "WireGuard installiert" : "WireGuard nicht installiert",
                        tone: config.helperInstalled ? .ok : .warn
                    )
                    StatusBadge(
                        text: config.tunnelRunning ? "Tunnel läuft" : "Tunnel gestoppt",
                        tone: config.tunnelRunning ? .ok : .warn
                    )
                }
                Spacer()
            }
            HStack(spacing: 12) {
                Text("Server-URL: \(serverURL)")
                    .font(.callout.monospaced())
                    .textSelection(.enabled)
                Spacer()
                Button {
                    showingConfig = true
                } label: {
                    Label("Konfiguration bearbeiten", systemImage: "gearshape")
                }
                .buttonStyle(.glass)
                .disabled(
                    localServer.wireguardBusy || !localServer.canManage
                        || localServer.wireguardConfig == nil
                )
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
            if let error = localServer.wireguardError {
                Label(error, systemImage: "exclamationmark.triangle")
                    .foregroundStyle(.orange)
                    .textSelection(.enabled)
            }
            if let message = localServer.wireguardMessage {
                Label(message, systemImage: "checkmark.circle")
                    .foregroundStyle(.green)
                    .textSelection(.enabled)
            }
        }
    }

    private func setRemoteAccess(_ enabled: Bool) {
        guard !localServer.wireguardBusy else { return }
        toggleEnabled = enabled
        Task {
            _ = await localServer.setRemoteAccess(enabled)
            syncToggle()
        }
    }

    private func syncToggle() {
        toggleEnabled = localServer.wireguardConfig?.enabled ?? false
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
