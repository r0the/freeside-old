import FreesideCore
import SwiftUI

struct RemoteAccessTabView: View {
    @EnvironmentObject private var localServer: LocalServerViewModel
    @EnvironmentObject private var viewModel: AppViewModel

    @State private var enabled = false
    @State private var endpoint = ""
    @State private var bind = "0.0.0.0"
    @State private var port = "8080"
    @State private var allowedCidrs = "10.77.0.0/24"
    @State private var interface = "utun7"
    @State private var listenPort = "51820"
    @State private var serverAddress = "10.77.0.1/24"
    @State private var presharedKey = true
    @State private var adminEnabled = true
    @State private var formError: String?

    private var config: WireguardServerConfig? { localServer.wireguardConfig }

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
                    statusPanel
                    configurationPanel
                    WireguardTabView(profile: localServer.isRunning && localServer.canManage
                        ? localServer.localServerProfile : nil)
                }
                .frame(maxWidth: 900, alignment: .leading)
            }
            .padding()
        }
        .task(id: localServer.isRunning) {
            await localServer.reloadWireguardConfig()
            apply(localServer.wireguardConfig)
        }
    }

    private var statusPanel: some View {
        GlassPanel(title: "Remote-Zugang") {
            HStack(spacing: 8) {
                StatusBadge(
                    text: config?.enabled == true ? "aktiv" : "deaktiviert",
                    tone: config?.enabled == true ? .ok : .neutral
                )
                if let config {
                    StatusBadge(
                        text: config.helperInstalled ? "Helfer installiert" : "Helfer fehlt",
                        tone: config.helperInstalled ? .ok : .warn
                    )
                    StatusBadge(
                        text: config.tunnelRunning ? "Tunnel läuft" : "Tunnel gestoppt",
                        tone: config.tunnelRunning ? .ok : .warn
                    )
                }
                Spacer()
            }
            if let config {
                if let effective = config.effectiveEndpoint, !effective.isEmpty {
                    Text("Effektiver Endpoint: \(effective)")
                        .font(.callout.monospaced())
                        .textSelection(.enabled)
                }
                Text("Der Helfer übernimmt wireguard-go, Interface, Route und wg setconf. Die gebündelten Tools werden mitgeliefert; eine Installation über Homebrew ist nicht nötig.")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                if !config.helperInstalled {
                    Text("Zum Starten des Tunnels wird einmalig ein Admin-Passwort für die Installation des Root-Helfers benötigt. Danach erfolgen Start, Stop und Konfigurationsänderungen ohne weitere Abfragen.")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
            } else {
                Text("Starte den lokalen Server, um den Remote-Zugang zu verwalten.")
                    .font(.callout)
                    .foregroundStyle(.secondary)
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
            Divider()
            HStack(spacing: 8) {
                if !localServer.isRunning, localServer.canManage, localServer.isInstalled {
                    Button("Server starten") {
                        Task {
                            await localServer.start()
                            await localServer.reloadWireguardConfig()
                            apply(localServer.wireguardConfig)
                        }
                    }
                    .buttonStyle(.glassProminent)
                    .disabled(localServer.isBusy || localServer.wireguardBusy)
                }
                if config?.helperInstalled == true {
                    Button("Helfer aktualisieren") {
                        Task { await localServer.installWireguardHelper() }
                    }
                    .buttonStyle(.glass)
                    .disabled(localServer.wireguardBusy || !localServer.canManage || localServer.binary == nil)
                    Button("Helfer entfernen", role: .destructive) {
                        Task { await localServer.removeWireguardHelper() }
                    }
                    .buttonStyle(.glass)
                    .disabled(localServer.wireguardBusy || !localServer.canManage)
                } else {
                    Button("Helfer installieren") {
                        Task { await localServer.installWireguardHelper() }
                    }
                    .buttonStyle(.glassProminent)
                    .disabled(localServer.wireguardBusy || !localServer.canManage || localServer.binary == nil)
                }
                Button("Aktualisieren") {
                    Task {
                        await localServer.refresh()
                        await localServer.reloadWireguardConfig()
                        apply(localServer.wireguardConfig)
                    }
                }
                .buttonStyle(.glass)
                .disabled(localServer.wireguardBusy)
            }
        }
    }

    private var configurationPanel: some View {
        GlassPanel(title: "WireGuard-Konfiguration") {
            Toggle("Remote-Zugang aktiviert", isOn: $enabled)
                .toggleStyle(.switch)
            field("Endpoint (optional)", text: $endpoint, prompt: "freeside.example.com:51820")
            Text("Leer lassen, um die DynDNS-Domain mit dem UDP-Port zu verwenden.")
                .font(.caption)
                .foregroundStyle(.secondary)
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
            Toggle("Preshared Key für neue Peers", isOn: $presharedKey)
                .toggleStyle(.switch)
            Toggle("wg-Status und Diagnose aktiv", isOn: $adminEnabled)
                .toggleStyle(.switch)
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
                Button("Speichern & Neustart") {
                    Task { await save() }
                }
                .buttonStyle(.glassProminent)
                .disabled(localServer.wireguardBusy || !localServer.canManage || !localServer.isRunning)
                Button("Zurücksetzen") {
                    apply(localServer.wireguardConfig)
                    formError = nil
                }
                .buttonStyle(.glass)
                .disabled(localServer.wireguardBusy)
            }
        }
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

    private func apply(_ config: WireguardServerConfig?) {
        guard let config else { return }
        enabled = config.enabled
        endpoint = config.endpoint ?? ""
        bind = config.bind
        port = String(config.port)
        allowedCidrs = config.allowedCidrs.joined(separator: ", ")
        interface = config.interface
        listenPort = String(config.listenPort)
        serverAddress = config.serverAddress
        presharedKey = config.presharedKey
        adminEnabled = config.wireguardAdminEnabled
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
        let trimmedEndpoint = endpoint.trimmingCharacters(in: .whitespacesAndNewlines)
        let update = WireguardConfigUpdate(
            enabled: enabled,
            bind: bind.trimmingCharacters(in: .whitespacesAndNewlines),
            port: numericPort,
            allowedCidrs: cidrs,
            interface: interface.trimmingCharacters(in: .whitespacesAndNewlines),
            listenPort: numericListen,
            serverAddress: serverAddress.trimmingCharacters(in: .whitespacesAndNewlines),
            endpoint: trimmedEndpoint.isEmpty ? nil : trimmedEndpoint,
            presharedKey: presharedKey,
            wireguardAdminEnabled: adminEnabled
        )
        if await localServer.saveWireguardConfig(update) {
            apply(localServer.wireguardConfig)
        }
    }
}
