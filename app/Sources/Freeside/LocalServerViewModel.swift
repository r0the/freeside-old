import Combine
import Foundation
import FreesideCore

@MainActor
final class LocalServerViewModel: ObservableObject {
    @Published var binary: FreesideBinary?
    @Published var binaryVersion: String?
    @Published var installedVersion: String?
    @Published var serviceStatus: ServiceStatus?
    @Published var doctorReport: DoctorReport?
    @Published var configExists = false
    @Published var message: String?
    @Published var isBusy = false
    @Published var lastRefreshedAt: Date?
    @Published var foreignServer: LocalServerProcess?
    @Published var foreignVersion: String?
    @Published var ddnsInfo: DdnsInfo?
    @Published var ddnsStatus: DdnsStatus?
    @Published var ddnsError: String?
    @Published var ddnsBusy = false
    @Published var modelCatalog: ModelCatalog?
    @Published var modelCatalogError: String?
    @Published var modelCatalogMessage: String?
    @Published var modelCatalogBusy = false

    private let client = FreesideClient()
    private var service: LocalService?
    private var monitorTask: Task<Void, Never>?
    private var autoUpdateAttempted: String?

    var configURL: URL {
        FileManager.default
            .urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
            .appendingPathComponent("Freeside/config.json")
    }

    init() {
        binary = FreesideBinary.resolve()
        service = binary.map { LocalService(binary: $0) }
        configExists = FileManager.default.fileExists(atPath: configURL.path)
        foreignServer = LocalServerDetector.detectForeignServer()
        startMonitoring()
        Task { [weak self] in await self?.refresh() }
    }

    /// The local API profile used for local-server-only endpoints. It is not
    /// persisted and always targets loopback.
    var localServerProfile: ServerProfile {
        let listen = doctorReport?.listen
        let rawHost = listen?.host ?? "127.0.0.1"
        let host = (rawHost.isEmpty || rawHost == "0.0.0.0" || rawHost == "::")
            ? "127.0.0.1" : rawHost
        let port = listen?.port ?? 8000
        let token = canManage && isRunning
            ? Self.readLocalManagementToken(configURL: configURL) : nil
        return ServerProfile(
            name: "Server", baseURL: "http://\(host):\(port)", kind: .local,
            managementToken: token
        )
    }

    /// Reads the server-generated token only for the local, same-user server.
    /// It is kept in memory and is never written to profiles.json or logs.
    private static func readLocalManagementToken(configURL: URL) -> String? {
        var stateFile = "~/Library/Application Support/Freeside/state.json"
        if let data = try? Data(contentsOf: configURL),
           let root = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
           let splash = root["splash"] as? [String: Any],
           let configured = splash["stateFile"] as? String,
           !configured.isEmpty
        {
            stateFile = configured
        }
        let expanded = (stateFile as NSString).expandingTildeInPath
        let tokenURL = URL(fileURLWithPath: expanded)
            .deletingLastPathComponent()
            .appendingPathComponent("management-token")
        guard let token = try? String(contentsOf: tokenURL, encoding: .utf8) else {
            return nil
        }
        let trimmed = token.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? nil : trimmed
    }

    var isForeignServer: Bool { foreignServer != nil }
    var canManage: Bool { foreignServer == nil }
    var isInstalled: Bool { foreignServer != nil || (serviceStatus?.plistExists ?? false) }
    var isRunning: Bool { foreignServer != nil || (serviceStatus?.loaded ?? false) }
    var needsUpdate: Bool {
        guard canManage, !isForeignServer, serviceStatus?.plistExists == true else { return false }
        return LocalServerVersion.needsUpdate(
            appVersion: binaryVersion, installedVersion: installedVersion)
    }

    func refresh() async {
        guard !isBusy else { return }
        isBusy = true
        defer { isBusy = false }
        await loadState()
        await autoUpdateIfNeeded()
    }

    private func loadState() async {
        refreshForeignServer()
        guard let service else {
            message = "Kein freeside-Binary gefunden (Bundle, FREESIDE_BINARY, PATH oder target/…)."
            lastRefreshedAt = Date()
            return
        }
        binaryVersion = try? await service.version()
        serviceStatus = try? await service.status()
        installedVersion = try? await service.installedVersion()
        configExists = FileManager.default.fileExists(atPath: configURL.path)
        doctorReport = try? await service.doctor()
        foreignVersion = nil
        if let foreign = foreignServer {
            let foreignService = LocalService(
                binary: FreesideBinary(url: URL(fileURLWithPath: foreign.binaryPath)))
            foreignVersion = try? await foreignService.version()
        }
        lastRefreshedAt = Date()
        if isRunning, canManage {
            await loadDdnsInfo()
            await loadModelCatalog()
        } else {
            modelCatalog = nil
        }
    }

    private func autoUpdateIfNeeded() async {
        guard needsUpdate, let targetVersion = binaryVersion else { return }
        let attemptKey = "\(installedVersion ?? "none")->\(targetVersion)"
        guard autoUpdateAttempted != attemptKey else { return }
        autoUpdateAttempted = attemptKey

        let previousVersion = installedVersion ?? "unbekannt"
        message = "Server-Version \(previousVersion) wird automatisch auf \(targetVersion) aktualisiert …"
        let installed = await installServer(label: "Automatische Aktualisierung")
        if installed {
            message = "Server automatisch auf Version \(targetVersion) aktualisiert."
        }
        await loadState()
    }

    private func refreshForeignServer() {
        let detected = LocalServerDetector.detectForeignServer()
        if detected != foreignServer {
            foreignServer = detected
            foreignVersion = nil
        }
    }

    private func startMonitoring() {
        monitorTask = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(nanoseconds: 5_000_000_000)
                guard let self, !Task.isCancelled else { return }
                self.refreshForeignServer()
            }
        }
    }

    private func perform(_ label: String, _ operation: () async throws -> String) async {
        isBusy = true
        defer { isBusy = false }
        do {
            message = try await operation()
            await loadState()
        } catch {
            message = "\(label) fehlgeschlagen: \(error.localizedDescription)"
        }
    }

    /// Seeds the config and installs the bundled server binary, restarting a
    /// running service so it picks up the new version.
    private func installServer(label: String) async -> Bool {
        guard let template = templateURL() else {
            message = "Kein Config-Template gefunden – \(label) abgebrochen."
            return false
        }
        do {
            _ = try ConfigInstaller.ensureConfig(template: template, destination: configURL)
            configExists = true
        } catch {
            message = "Config konnte nicht angelegt werden: \(error.localizedDescription)"
            return false
        }
        guard let service else {
            message = "Kein Binary gefunden."
            return false
        }
        let wasRunning = isRunning
        do {
            var output = try await service.install(force: true)
            if wasRunning {
                let restartOutput = try await service.restart()
                if !restartOutput.isEmpty {
                    output += "\n" + restartOutput
                }
            }
            message = output
            return true
        } catch {
            message = "\(label) fehlgeschlagen: \(error.localizedDescription)"
            return false
        }
    }

    func install() async {
        isBusy = true
        defer { isBusy = false }
        _ = await installServer(label: "Installation")
        await loadState()
    }

    func start() async {
        await perform("Start") { try await self.service?.start() ?? "Kein Binary gefunden." }
    }

    func stop() async {
        await perform("Stopp") { try await self.service?.stop() ?? "Kein Binary gefunden." }
    }

    func restart() async {
        await perform("Neustart") { try await self.service?.restart() ?? "Kein Binary gefunden." }
    }

    func uninstall() async {
        await perform("Deinstallation") { try await self.service?.uninstall() ?? "Kein Binary gefunden." }
    }

    /// Updates the host-level DynDNS configuration via the local CLI. A
    /// running server reloads the DDNS section from config.json.
    func saveDdnsConfig(_ update: DdnsConfigUpdate) async throws -> String {
        guard let service else {
            throw FreesideError.unreachable("Kein lokales Binary gefunden.")
        }
        return try await service.saveDdnsConfig(update)
    }

    // MARK: - Model catalog (local server)

    func clearModelCatalogFeedback() {
        modelCatalogError = nil
        modelCatalogMessage = nil
    }

    func loadModelCatalog(clearError: Bool = true) async {
        guard canManage, isRunning else {
            modelCatalog = nil
            if clearError { modelCatalogError = nil }
            return
        }
        let profile = localServerProfile
        do {
            let catalog = try await client.modelCatalog(for: profile)
            guard !Task.isCancelled else { return }
            modelCatalog = catalog
            if clearError { modelCatalogError = nil }
        } catch {
            guard !Task.isCancelled else { return }
            modelCatalogError = error.localizedDescription
        }
    }

    func loadModelPresets() async -> [ModelPreset] {
        guard canManage, isRunning else { return [] }
        do {
            let response = try await client.modelPresets(for: localServerProfile)
            return response.models
        } catch {
            return []
        }
    }

    private func performModelChange(
        _ operation: () async throws -> String
    ) async -> Bool {
        guard canManage, isRunning else {
            modelCatalogError = "Der lokale Server muss laufen, um Modelle zu verwalten."
            modelCatalogMessage = nil
            return false
        }
        modelCatalogBusy = true
        defer { modelCatalogBusy = false }
        do {
            let message = try await operation()
            modelCatalogMessage = message
            modelCatalogError = nil
            await loadModelCatalog(clearError: false)
            return true
        } catch {
            modelCatalogError = error.localizedDescription
            modelCatalogMessage = nil
            return false
        }
    }

    @discardableResult
    func addModel(_ request: ModelAddRequest) async -> Bool {
        let profile = localServerProfile
        return await performModelChange {
            let model = try await self.client.addModel(for: profile, request: request)
            return "Modell \(model.name) hinzugefügt (Key \(model.key))."
        }
    }

    @discardableResult
    func renameModel(key: String, name: String, aliases: [String]) async -> Bool {
        let profile = localServerProfile
        return await performModelChange {
            let model = try await self.client.renameModel(
                for: profile,
                key: key,
                request: ModelRenameRequest(name: name, aliases: aliases))
            return "Modell \(model.name) aktualisiert (Key \(model.key))."
        }
    }

    @discardableResult
    func setDefaultModel(key: String) async -> Bool {
        let profile = localServerProfile
        return await performModelChange {
            let model = try await self.client.setDefaultModel(for: profile, key: key)
            return "\(model.name) ist jetzt das Standardmodell."
        }
    }

    @discardableResult
    func removeModel(key: String, newDefault: String? = nil) async -> Bool {
        let profile = localServerProfile
        return await performModelChange {
            let model = try await self.client.removeModel(
                for: profile, key: key, newDefault: newDefault)
            return "\(model.name) aus dem Katalog entfernt – die Gewichte bleiben erhalten."
        }
    }

    @discardableResult
    func downloadModel(key: String) async -> Bool {
        let profile = localServerProfile
        return await performModelChange {
            let response = try await self.client.downloadModel(for: profile, model: key)
            let label = response.model ?? key
            return "Download für \(label) gestartet."
        }
    }

    @discardableResult
    func cancelModelDownload(key: String) async -> Bool {
        let profile = localServerProfile
        return await performModelChange {
            let response = try await self.client.cancelModelDownload(for: profile, model: key)
            let label = response.model ?? key
            return "Download für \(label) wird abgebrochen."
        }
    }

    @discardableResult
    func switchModel(key: String) async -> Bool {
        let profile = localServerProfile
        return await performModelChange {
            let response = try await self.client.switchModel(for: profile, model: key)
            let label = response.model ?? key
            return "Modell \(label) wird geladen."
        }
    }

    @discardableResult
    func downloadLora(key: String) async -> Bool {
        let profile = localServerProfile
        return await performModelChange {
            let response = try await self.client.downloadLora(for: profile, model: key)
            return "LoRA \(response.id ?? key) ist verfügbar."
        }
    }

    @discardableResult
    func deleteModelWeights(key: String) async -> Bool {
        let profile = localServerProfile
        return await performModelChange {
            let result = try await self.client.deleteModelWeights(for: profile, key: key)
            let name = result.name ?? key
            let freed = result.bytesFreed.map { formatByteCount($0) } ?? "0 B"
            return "Gewichte von \(name) gelöscht (\(freed) frei)."
        }
    }

    // MARK: - DynDNS (local server)

    func loadDdnsInfo() async {
        let profile = localServerProfile
        do {
            let info = try await client.ddns(for: profile)
            guard !Task.isCancelled else { return }
            ddnsInfo = info
            ddnsStatus = info.status ?? ddnsStatus
            ddnsError = nil
        } catch {
            guard !Task.isCancelled else { return }
            ddnsError = error.localizedDescription
        }
    }

    @discardableResult
    func saveDdns(_ update: DdnsConfigUpdate) async -> Bool {
        guard canManage else {
            ddnsError = "Die DynDNS-Konfiguration kann nur für den lokalen Server geändert werden."
            return false
        }
        let profile = localServerProfile
        ddnsBusy = true
        defer { ddnsBusy = false }
        do {
            _ = try await saveDdnsConfig(update)
            var latest: DdnsInfo?
            for _ in 0..<15 {
                try? await Task.sleep(nanoseconds: 200_000_000)
                guard !Task.isCancelled else { return false }
                if let info = try? await client.ddns(for: profile) {
                    latest = info
                    if Self.ddnsInfo(info, matches: update) { break }
                }
            }
            guard !Task.isCancelled else { return false }
            if let latest {
                ddnsInfo = latest
                ddnsStatus = latest.status ?? ddnsStatus
            }
            ddnsError = nil
            return true
        } catch {
            guard !Task.isCancelled else { return false }
            ddnsError = error.localizedDescription
            return false
        }
    }

    private nonisolated static func ddnsInfo(_ info: DdnsInfo, matches update: DdnsConfigUpdate) -> Bool {
        let tokenMatches: Bool
        if update.clearToken {
            tokenMatches = !info.tokenSet
        } else if let token = update.token, !token.isEmpty {
            tokenMatches = info.tokenSet
        } else {
            tokenMatches = true
        }
        return info.enabled == update.enabled
            && info.updateUrl == update.updateUrl
            && info.domain == update.domain
            && info.ipCheckUrl == update.ipCheckUrl
            && abs(info.intervalSeconds - update.intervalSeconds) < 0.001
            && tokenMatches
    }

    func checkDdns() async {
        let profile = localServerProfile
        ddnsBusy = true
        defer { ddnsBusy = false }
        do {
            let info = try await client.ddnsCheck(for: profile)
            guard !Task.isCancelled else { return }
            ddnsInfo = info
            ddnsStatus = info.status ?? ddnsStatus
            ddnsError = nil
        } catch {
            guard !Task.isCancelled else { return }
            ddnsError = error.localizedDescription
        }
    }

    func updateDdnsNow(force: Bool = true) async {
        let profile = localServerProfile
        ddnsBusy = true
        defer { ddnsBusy = false }
        do {
            let info = try await client.ddnsUpdate(for: profile, force: force)
            guard !Task.isCancelled else { return }
            ddnsInfo = info
            ddnsStatus = info.status ?? ddnsStatus
            ddnsError = nil
        } catch {
            guard !Task.isCancelled else { return }
            ddnsError = error.localizedDescription
        }
    }

    private func templateURL() -> URL? {
        if let bundled = Bundle.main.url(forResource: "config.example", withExtension: "json") {
            return bundled
        }
        let cwd = URL(fileURLWithPath: FileManager.default.currentDirectoryPath)
        for relative in ["../config.example.json", "config.example.json"] {
            let candidate = cwd.appendingPathComponent(relative).standardizedFileURL
            if FileManager.default.fileExists(atPath: candidate.path) { return candidate }
        }
        return nil
    }
}
