import FreesideCore
import SwiftUI

struct LocalServerView: View {
    @EnvironmentObject private var localServer: LocalServerViewModel

    private var splashChecks: [DoctorCheck] {
        localServer.doctorReport?.checks.filter { $0.name.hasPrefix("splash") } ?? []
    }

    private var otherChecks: [DoctorCheck] {
        localServer.doctorReport?.checks.filter { !$0.name.hasPrefix("splash") } ?? []
    }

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
                    splashCheckPanel
                    serviceCard
                    otherChecksPanel
                }
                .frame(maxWidth: 720, alignment: .leading)
            }
            .padding()
        }
        .navigationTitle("Splash")
        .task { await localServer.refresh() }
    }

    // MARK: - Splash check (top section)

    private var splashCheckPanel: some View {
        let report = localServer.doctorReport
        let splash = report?.dependencies?.splash
        let checks = splashChecks
        let healthy = splash?.supported == true && !checks.isEmpty && checks.allSatisfy(\.ok)

        return VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 8) {
                Circle()
                    .fill(healthy ? Color.green : Color.secondary.opacity(0.5))
                    .frame(width: 9, height: 9)
                Text("Splash").font(.headline)
                splashBadge(splash, hasReport: report != nil)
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
            Divider()
            if localServer.isForeignServer {
                Text("Die Splash-Prüfung ist für den Server eines anderen Benutzers nicht verfügbar.")
                    .foregroundStyle(.secondary)
            } else if let report {
                if checks.isEmpty {
                    Text("Keine Splash-Prüfungen im Diagnosebericht enthalten.")
                        .foregroundStyle(.secondary)
                } else {
                    checkList(checks)
                }
                if report.hasProblems && checks.allSatisfy(\.ok) {
                    Label("Andere Prüfungen melden Probleme (siehe weitere Checks).", systemImage: "exclamationmark.triangle.fill")
                        .font(.caption)
                        .foregroundStyle(.orange)
                }
            } else {
                Text("Noch keine Splash-Prüfung gelaufen.").foregroundStyle(.secondary)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(12)
        .glassEffect(.regular, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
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

    // MARK: - Other doctor checks

    @ViewBuilder
    private var otherChecksPanel: some View {
        if !localServer.isForeignServer, let report = localServer.doctorReport {
            if !otherChecks.isEmpty {
                VStack(alignment: .leading, spacing: 10) {
                    HStack(spacing: 8) {
                        Label(
                            report.hasProblems ? "Probleme gefunden" : "Alles OK",
                            systemImage: report.hasProblems ? "exclamationmark.triangle.fill" : "checkmark.circle.fill"
                        )
                        .foregroundStyle(report.hasProblems ? .orange : .green)
                        .font(.headline)
                        Spacer()
                    }
                    checkList(otherChecks)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(12)
                .glassEffect(.regular, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
            }
        }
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
