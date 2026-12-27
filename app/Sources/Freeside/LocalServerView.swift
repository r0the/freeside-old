import FreesideCore
import SwiftUI

struct LocalServerView: View {
    @EnvironmentObject private var localServer: LocalServerViewModel

    var body: some View {
        TabView {
            serverTab
                .tabItem { Label("Server", systemImage: "server.rack") }
            RemoteAccessTabView()
                .tabItem { Label("Remote-Zugang", systemImage: "lock.shield") }
        }
        .navigationTitle("Lokale Server")
        .task { await localServer.refresh() }
    }

    private var serverTab: some View {
        ScrollView {
            GlassEffectContainer(spacing: 16) {
                VStack(alignment: .leading, spacing: 16) {
                    if let lastRefreshedAt = localServer.lastRefreshedAt {
                        Text("Zuletzt aktualisiert: \(lastRefreshedAt.formatted(date: .omitted, time: .standard))")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                    if let foreign = localServer.foreignServer {
                        Label(
                            "Der lokale Server läuft unter dem Benutzer \(foreign.user) (PID \(foreign.pid)) und kann hier nicht gesteuert werden.",
                            systemImage: "person.crop.circle.badge.exclamationmark"
                        )
                        .padding(10)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .glassEffect(.regular, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    }
                    if let message = localServer.message {
                        Label(message, systemImage: "info.circle")
                            .padding(10)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .glassEffect(.regular, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    }
                    if let tunnelError = localServer.wireguardConfig?.helperError,
                       !tunnelError.isEmpty {
                        VStack(alignment: .leading, spacing: 3) {
                            Label(
                                "Der Server läuft, aber der WireGuard-Tunnel konnte nicht gestartet werden.",
                                systemImage: "exclamationmark.triangle.fill"
                            )
                            .foregroundStyle(.orange)
                            .font(.callout.weight(.semibold))
                            Text(tunnelError)
                                .font(.caption.monospaced())
                                .foregroundStyle(.orange)
                                .textSelection(.enabled)
                        }
                        .padding(10)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(
                            .orange.opacity(0.12),
                            in: RoundedRectangle(cornerRadius: 12, style: .continuous)
                        )
                    }
                    serviceCard
                }
            }
            .padding()
        }
    }

    private var serviceCard: some View {
        VStack(alignment: .leading, spacing: 12) {
            installationPanel
            runtimePanel
        }
        .frame(maxWidth: 720, alignment: .leading)
    }

    private var installationStatusText: String {
        if let foreign = localServer.foreignServer {
            return "Installiert (Benutzer \(foreign.user))"
        }
        return localServer.isInstalled ? "Installiert" : "Nicht installiert"
    }

    private var runtimeStatusText: String {
        if let foreign = localServer.foreignServer {
            return "Gestartet (Benutzer \(foreign.user))"
        }
        return localServer.isRunning ? "Gestartet" : "Gestoppt"
    }

    private var installationPanel: some View {
        VStack(alignment: .leading, spacing: 10) {
            panelHeader(
                "Installation",
                active: localServer.isInstalled,
                statusText: installationStatusText
            )
            VStack(alignment: .leading, spacing: 6) {
                if let foreign = localServer.foreignServer {
                    infoRow("Binary", foreign.binaryPath, monospaced: true)
                    infoRow("Version", localServer.foreignVersion.map { "v\($0)" } ?? "–", monospaced: true)
                    infoRow("Config", foreign.configPath ?? "–", monospaced: true)
                    infoRow("Benutzer", foreign.user, monospaced: true)
                } else if let binary = localServer.binary {
                    infoRow("Binary", binary.url.path, monospaced: true)
                    infoRow("Version", localServer.binaryVersion.map { "v\($0)" } ?? "–", monospaced: true)
                    infoRow(
                        "Server-Version",
                        localServer.installedVersion.map { "v\($0)" }
                            ?? (localServer.isInstalled ? "–" : "Nicht installiert"),
                        monospaced: true
                    )
                    infoRow(
                        "Config",
                        localServer.configExists ? localServer.configURL.path : "–",
                        monospaced: true
                    )
                } else {
                    Label("Kein freeside-Binary gefunden.", systemImage: "exclamationmark.triangle")
                        .foregroundStyle(.orange)
                    infoRow(
                        "Config",
                        localServer.configExists ? localServer.configURL.path : "–",
                        monospaced: true
                    )
                }
            }
            Divider()
            GlassEffectContainer(spacing: 8) {
                HStack(spacing: 8) {
                    glassButton(
                        localServer.needsUpdate ? "Aktualisieren" : "Installieren",
                        isPrimary: !localServer.isInstalled || localServer.needsUpdate,
                        disabled: localServer.isBusy || !localServer.canManage || localServer.binary == nil
                            || (localServer.isInstalled && !localServer.needsUpdate)
                    ) { await localServer.install() }
                    glassButton(
                        "Deinstallieren",
                        role: .destructive,
                        disabled: localServer.isBusy || !localServer.canManage || localServer.binary == nil || !localServer.isInstalled
                    ) { await localServer.uninstall() }
                }
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(12)
        .glassEffect(.regular, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
    }

    private var runtimePanel: some View {
        VStack(alignment: .leading, spacing: 10) {
            panelHeader(
                "Betrieb",
                active: localServer.isRunning,
                statusText: runtimeStatusText
            )
            if let foreign = localServer.foreignServer {
                infoRow("PID", "\(foreign.pid)", monospaced: true)
            } else if let pid = localServer.serviceStatus?.pid {
                infoRow("PID", "\(pid)", monospaced: true)
            }
            Divider()
            GlassEffectContainer(spacing: 8) {
                HStack(spacing: 8) {
                    glassButton(
                        "Starten",
                        isPrimary: localServer.isInstalled && !localServer.isRunning,
                        disabled: localServer.isBusy || !localServer.canManage || localServer.binary == nil || !localServer.isInstalled || localServer.isRunning
                    ) { await localServer.start() }
                    glassButton(
                        "Neustarten",
                        disabled: localServer.isBusy || !localServer.canManage || localServer.binary == nil || !localServer.isRunning
                    ) { await localServer.restart() }
                    glassButton(
                        "Beenden",
                        disabled: localServer.isBusy || !localServer.canManage || localServer.binary == nil || !localServer.isRunning
                    ) { await localServer.stop() }
                }
            }
            Divider()
            Text("Diagnose").font(.headline)
            if localServer.isForeignServer {
                Text("Diagnose ist für den Server eines anderen Benutzers nicht verfügbar.")
                    .foregroundStyle(.secondary)
            } else if let report = localServer.doctorReport {
                Label(
                    report.hasProblems ? "Probleme gefunden" : "Alles OK",
                    systemImage: report.hasProblems ? "exclamationmark.triangle.fill" : "checkmark.circle.fill"
                )
                .foregroundStyle(report.hasProblems ? .orange : .green)
                ForEach(report.checks, id: \.name) { check in
                    HStack(alignment: .firstTextBaseline, spacing: 6) {
                        Image(systemName: check.ok ? "checkmark.circle.fill" : "xmark.circle.fill")
                            .foregroundStyle(check.ok ? .green : .red)
                        Text(check.detail)
                    }
                }
            } else {
                Text("Noch keine Diagnose gelaufen.").foregroundStyle(.secondary)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(12)
        .glassEffect(.regular, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
    }

    private func panelHeader(_ title: String, active: Bool, statusText: String) -> some View {
        HStack(spacing: 8) {
            Circle()
                .fill(active ? Color.green : Color.secondary.opacity(0.5))
                .frame(width: 9, height: 9)
            Text(title).font(.headline)
            Text(statusText)
                .font(.callout)
                .foregroundStyle(.secondary)
            Spacer()
        }
    }

    private func infoRow(_ label: String, _ value: String, monospaced: Bool = false) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Text(label)
                .foregroundStyle(.secondary)
                .frame(width: 130, alignment: .leading)
            Text(value)
                .font(monospaced ? .callout.monospaced() : .callout)
                .lineLimit(1)
                .truncationMode(.middle)
                .textSelection(.enabled)
            Spacer(minLength: 0)
        }
    }

    @ViewBuilder
    private func glassButton(
        _ title: String,
        role: ButtonRole? = nil,
        isPrimary: Bool = false,
        disabled: Bool,
        action: @escaping () async -> Void
    ) -> some View {
        let button = Button(role: role) {
            Task { await action() }
        } label: {
            Text(title)
        }
        .disabled(disabled)
        if isPrimary {
            button.buttonStyle(.glassProminent)
        } else {
            button.buttonStyle(.glass)
        }
    }

}
