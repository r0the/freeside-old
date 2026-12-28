import FreesideCore
import SwiftUI

struct DdnsTabView: View {
    @EnvironmentObject private var viewModel: AppViewModel

    @State private var enabled = false
    @State private var updateUrl = ""
    @State private var domain = ""
    @State private var ipCheckUrl = ""
    @State private var intervalText = "300"
    @State private var token = ""
    @State private var clearToken = false
    @State private var notice: String?
    @State private var localError: String?

    private var status: DdnsStatus? {
        viewModel.ddnsStatus ?? viewModel.ddnsInfo?.status ?? viewModel.status?.ddns
    }

    private var tokenSet: Bool {
        viewModel.ddnsInfo?.tokenSet ?? false
    }

    private var errorText: String? {
        localError ?? viewModel.ddnsError
    }

    var body: some View {
        ScrollView {
            GlassEffectContainer(spacing: 16) {
                VStack(alignment: .leading, spacing: 16) {
                    statusPanel
                    settingsPanel
                }
                .frame(maxWidth: 900, alignment: .leading)
            }
            .padding()
        }
        .task(id: viewModel.selectedProfileID) {
            let profileID = viewModel.selectedProfileID
            notice = nil
            localError = nil
            await viewModel.loadDdnsInfo()
            if viewModel.selectedProfileID == profileID,
               let info = viewModel.ddnsInfo {
                apply(info)
            }
        }
        .onChange(of: token) { _, newValue in
            if !newValue.isEmpty { clearToken = false }
        }
    }

    // MARK: - Status

    private var statusPanel: some View {
        let st = status
        let badge = resultBadge(st?.lastResult)
        return GlassPanel(title: "DynDNS-Status") {
            HStack(spacing: 8) {
                StatusBadge(text: badge.0, tone: badge.1)
                if let enabled = st?.enabled {
                    Text(enabled ? "aktiv" : "deaktiviert")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
                Spacer()
                if let interval = st?.intervalSeconds ?? viewModel.ddnsInfo?.intervalSeconds {
                    Text("Intervall \(formatInterval(interval)) s")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
            }
            LazyVGrid(columns: [GridItem(.adaptive(minimum: 180), spacing: 8)], alignment: .leading, spacing: 8) {
                StatTile(label: "Aktuelle IP", value: st?.currentIp ?? "–")
                StatTile(label: "Zuletzt gemeldet", value: st?.lastReportedIp ?? "–")
                StatTile(label: "Letzte Prüfung", value: formatDateTime(st?.lastCheckAt))
                StatTile(label: "Letztes Update", value: formatDateTime(st?.lastUpdateAt))
                StatTile(
                    label: "HTTP-Status",
                    value: st?.lastHttpStatus.map(String.init) ?? "–"
                )
                StatTile(label: "Domain", value: viewModel.ddnsInfo?.domain ?? "–")
            }
            if let error = st?.lastError, !error.isEmpty {
                Label(error, systemImage: "exclamationmark.triangle.fill")
                    .foregroundStyle(.orange)
                    .textSelection(.enabled)
            }
            if let notice {
                Label(notice, systemImage: "checkmark.circle")
                    .foregroundStyle(.green)
            }
            if let errorText {
                Label(errorText, systemImage: "exclamationmark.triangle")
                    .foregroundStyle(.orange)
                    .textSelection(.enabled)
            }
            Divider()
            HStack(spacing: 8) {
                Button {
                    Task {
                        localError = nil
                        notice = nil
                        await viewModel.checkDdns()
                        if viewModel.ddnsError == nil {
                            notice = "IP geprüft."
                        }
                    }
                } label: {
                    Text("IP prüfen")
                }
                .buttonStyle(.glass)
                .disabled(
                    viewModel.ddnsBusy || !viewModel.isLocalProfile
                        || (viewModel.ddnsInfo?.ipCheckUrl.isEmpty ?? true)
                )

                Button {
                    Task {
                        localError = nil
                        notice = nil
                        await viewModel.updateDdnsNow(force: true)
                        if viewModel.ddnsError == nil {
                            notice = "Update ausgeführt."
                        }
                    }
                } label: {
                    Text("Jetzt aktualisieren")
                }
                .buttonStyle(.glassProminent)
                .disabled(
                    viewModel.ddnsBusy || !viewModel.isLocalProfile
                        || !(st?.enabled ?? viewModel.ddnsInfo?.enabled ?? false)
                )
            }
        }
    }

    // MARK: - Configuration

    private var settingsPanel: some View {
        GlassPanel(title: "DynDNS-Konfiguration") {
            if !viewModel.isLocalProfile {
                Label(
                    "Die DynDNS-Konfiguration wird lokal über die App geändert; für Remote-Profile ist sie hier schreibgeschützt.",
                    systemImage: "lock"
                )
                .font(.caption)
                .foregroundStyle(.secondary)
                .textSelection(.enabled)
            }
            Toggle("DynDNS aktiviert", isOn: $enabled)
                .toggleStyle(.switch)
            Divider()
            field(
                "Update-URL",
                text: $updateUrl,
                prompt: "https://dyndns.example/update?hostname={domain}&myip={ip}&token={token}"
            )
            Text("Platzhalter: {ip}, {domain}, {token}. Nur https://-URLs, die Werte werden URL-kodiert eingesetzt.")
                .font(.caption)
                .foregroundStyle(.secondary)
            field("Domain", text: $domain, prompt: "example.com")
            field("IP-Check-URL (Klartext-IP)", text: $ipCheckUrl, prompt: "https://api.ipify.org")
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Text("Intervall (Sekunden)")
                    .foregroundStyle(.secondary)
                    .frame(width: 180, alignment: .leading)
                TextField("300", text: $intervalText)
                    .textFieldStyle(.roundedBorder)
                    .frame(width: 120)
            }
            VStack(alignment: .leading, spacing: 4) {
                Text("Token")
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(.secondary)
                SecureField(tokenPlaceholder, text: $token)
                    .textFieldStyle(.roundedBorder)
                    .autocorrectionDisabled()
                Text(tokenHint)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                if tokenSet && token.isEmpty && viewModel.ddnsInfo?.tokenSource != "env" {
                    Toggle("Token entfernen", isOn: $clearToken)
                        .toggleStyle(.switch)
                }
            }
            if let errorText {
                Label(errorText, systemImage: "exclamationmark.triangle")
                    .foregroundStyle(.orange)
                    .textSelection(.enabled)
            }
            if let notice {
                Label(notice, systemImage: "checkmark.circle")
                    .foregroundStyle(.green)
            }
            Divider()
            HStack(spacing: 8) {
                Button {
                    Task { await save() }
                } label: {
                    Text("Speichern")
                }
                .buttonStyle(.glassProminent)
                .disabled(viewModel.ddnsBusy)

                Button {
                    Task {
                        localError = nil
                        notice = nil
                        await viewModel.loadDdnsInfo()
                        if viewModel.ddnsError == nil, let info = viewModel.ddnsInfo {
                            apply(info)
                            notice = "Neu geladen."
                        }
                    }
                } label: {
                    Text("Zurücksetzen")
                }
                .buttonStyle(.glass)
                .disabled(viewModel.ddnsBusy)
            }
        }
        .disabled(!viewModel.isLocalProfile)
    }

    private var tokenPlaceholder: String {
        if tokenSet {
            return "Token gesetzt – leer lassen zum Behalten"
        }
        return "Token (optional, falls nicht in der URL verwendet)"
    }

    private var tokenHint: String {
        switch viewModel.ddnsInfo?.tokenSource {
        case "env":
            return "FREESIDE_DDNS_TOKEN ist gesetzt und wird verwendet."
        case "config":
            return "Token ist in der Konfiguration gespeichert."
        default:
            return "Kein Token gespeichert."
        }
    }

    private func field(
        _ label: String,
        text: Binding<String>,
        prompt: String
    ) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(label)
                .font(.caption.weight(.semibold))
                .foregroundStyle(.secondary)
            TextField(prompt, text: text)
                .textFieldStyle(.roundedBorder)
                .autocorrectionDisabled()
        }
    }

    private func save() async {
        localError = nil
        notice = nil
        let trimmedInterval = intervalText.trimmingCharacters(in: .whitespacesAndNewlines)
        let normalizedInterval = trimmedInterval.replacingOccurrences(of: ",", with: ".")
        guard let interval = Double(normalizedInterval), interval.isFinite, interval > 0 else {
            localError = "Das Intervall muss eine positive Zahl in Sekunden sein."
            return
        }
        let update = DdnsConfigUpdate(
            enabled: enabled,
            updateUrl: updateUrl.trimmingCharacters(in: .whitespacesAndNewlines),
            domain: domain.trimmingCharacters(in: .whitespacesAndNewlines),
            ipCheckUrl: ipCheckUrl.trimmingCharacters(in: .whitespacesAndNewlines),
            intervalSeconds: interval,
            token: token.isEmpty ? nil : token,
            clearToken: clearToken && token.isEmpty
        )
        if await viewModel.saveDdns(update) {
            if let info = viewModel.ddnsInfo {
                apply(info)
            }
            notice = "Gespeichert."
        }
    }

    private func apply(_ info: DdnsInfo) {
        enabled = info.enabled
        updateUrl = info.updateUrl
        domain = info.domain
        ipCheckUrl = info.ipCheckUrl
        intervalText = formatInterval(info.intervalSeconds)
        token = ""
        clearToken = false
    }

    private func formatInterval(_ value: Double) -> String {
        if value.rounded() == value {
            return String(Int(value))
        }
        return String(format: "%.1f", value)
    }

    private func resultBadge(_ result: String?) -> (String, BadgeTone) {
        switch result {
        case "updated": return ("Aktualisiert", .ok)
        case "unchanged": return ("Unverändert", .ok)
        case "idle": return ("Bereit", .neutral)
        case "disabled": return ("Deaktiviert", .neutral)
        case "error": return ("Fehler", .err)
        default: return ("–", .neutral)
        }
    }
}
