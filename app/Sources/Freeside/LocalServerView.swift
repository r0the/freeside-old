import FreesideCore
import SwiftUI

struct LocalServerView: View {
    @EnvironmentObject private var localServer: LocalServerViewModel

    var body: some View {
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
                    Text("Server-Management")
                        .font(.title3.weight(.semibold))
                        .padding(.horizontal, 2)
                    serviceCard
                    doctorPanel
                }
                .frame(maxWidth: 720, alignment: .leading)
            }
            .padding()
        }
        .navigationTitle("Server")
        .task { await localServer.refresh() }
    }

    // MARK: - Doctor

    private var doctorPanel: some View {
        let report = localServer.doctorReport
        let splash = report?.dependencies?.splash
        let checks = report?.checks ?? []
        let checkDetails = Set(checks.map(\.detail))
        let extraProblems = (report?.problems ?? []).filter { !checkDetails.contains($0) }
        let hasProblems = (report?.hasProblems ?? false) || checks.contains { !$0.ok }

        return VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 8) {
                Circle()
                    .fill(report == nil ? Color.secondary.opacity(0.5) : (hasProblems ? Color.orange : Color.green))
                    .frame(width: 9, height: 9)
                Text("Doctor").font(.headline)
                if report != nil {
                    StatusBadge(
                        text: hasProblems ? "Probleme gefunden" : "Alles OK",
                        tone: hasProblems ? .warn : .ok
                    )
                } else {
                    StatusBadge(text: "Nicht geprüft", tone: .neutral)
                }
                Spacer()
            }
            if localServer.isForeignServer {
                Text("Die Doctor-Prüfung ist für den Server eines anderen Benutzers nicht verfügbar.")
                    .foregroundStyle(.secondary)
            } else if report != nil {
                splashSummary(splash)
                if !extraProblems.isEmpty {
                    VStack(alignment: .leading, spacing: 4) {
                        ForEach(extraProblems, id: \.self) { problem in
                            Label(problem, systemImage: "exclamationmark.triangle.fill")
                                .font(.callout)
                                .foregroundStyle(.orange)
                                .textSelection(.enabled)
                        }
                    }
                }
                Divider()
                if checks.isEmpty {
                    Text("Keine Prüfungen im Diagnosebericht enthalten.")
                        .foregroundStyle(.secondary)
                } else {
                    checkList(checks)
                }
            } else {
                Text("Noch keine Doctor-Prüfung gelaufen.").foregroundStyle(.secondary)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(12)
        .glassEffect(.regular, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
    }

    private func splashSummary(_ splash: DependencyStatus.Splash?) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 8) {
                Text("Splash")
                    .font(.callout.weight(.semibold))
                splashBadge(splash, hasReport: true)
                if let version = splash?.version {
                    Text("Version \(version)")
                        .font(.callout)
                        .foregroundStyle(.secondary)
                }
                Spacer()
                if let source = splash?.source {
                    Text(sourceLabel(source))
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
            }
            if let warning = splash?.warning, !warning.isEmpty {
                Label(warning, systemImage: "exclamationmark.triangle.fill")
                    .foregroundStyle(.orange)
                    .textSelection(.enabled)
            }
        }
    }

    private func splashBadge(
        _ splash: DependencyStatus.Splash?, hasReport: Bool
    ) -> some View {
        if let splash {
            if splash.version == nil {
                return AnyView(StatusBadge(text: "Nicht gefunden", tone: .err))
            }
            return AnyView(StatusBadge(
                text: splash.supported ? "Unterstützt" : "Nicht unterstützt",
                tone: splash.supported ? .ok : .err
            ))
        }
        if hasReport {
            return AnyView(StatusBadge(text: "Nicht gefunden", tone: .err))
        }
        return AnyView(StatusBadge(text: "Nicht geprüft", tone: .neutral))
    }

    private func sourceLabel(_ source: String) -> String {
        switch source {
        case "bundled": return "gebündelt"
        case "system": return "System"
        case "configured": return "konfiguriert"
        default: return source
        }
    }

    private func checkList(_ checks: [DoctorCheck]) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            ForEach(checks, id: \.name) { check in
                HStack(alignment: .firstTextBaseline, spacing: 6) {
                    Image(systemName: check.ok ? "checkmark.circle.fill" : "xmark.circle.fill")
                        .foregroundStyle(check.ok ? .green : .red)
                    Text(check.detail)
                        .textSelection(.enabled)
                }
            }
        }
    }

    // MARK: - Installation and operation

    private var serviceCard: some View {
        VStack(alignment: .leading, spacing: 12) {
            installationPanel
            runtimePanel
        }
        .frame(maxWidth: .infinity, alignment: .leading)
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
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(12)
        .glassEffect(.regular, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
    }

    // MARK: - Helpers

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
