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
    @Published var wireguardConfig: WireguardServerConfig?
    @Published var wireguardError: String?
    @Published var wireguardMessage: String?
    @Published var wireguardBusy = false
    @Published var helperTunnel: HelperTunnelStatus?
    @Published var clientTunnelError: String?
    @Published var clientTunnelMessage: String?
    @Published var ddnsInfo: DdnsInfo?
    @Published var ddnsStatus: DdnsStatus?
    @Published var ddnsError: String?
    @Published var ddnsBusy = false
    @Published var publicIP: String?
    @Published var publicIPError: String?
    @Published var publicIPBusy = false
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
            await reloadWireguardConfig()
        } else {
            wireguardConfig = nil
        }
        if canManage, let helperService = self.service {
            helperTunnel = try? await helperService.helperTunnelStatus()
        } else {
            helperTunnel = nil
        }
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

    func reloadWireguardConfig() async {
        guard isRunning, canManage else {
            wireguardConfig = nil
            return
        }
        do {
            wireguardConfig = try await client.wireguardConfig(for: localServerProfile)
            wireguardError = nil
        } catch {
            wireguardError = error.localizedDescription
            wireguardConfig = nil
        }
    }

    @discardableResult
    func saveWireguardConfig(
        _ update: WireguardConfigUpdate,
        successMessage: String = "Remote-Zugang gespeichert und Server neu gestartet."
    ) async -> Bool {
        guard canManage, isRunning else {
            wireguardError = "Der lokale Server muss laufen, um die Konfiguration zu ändern."
            return false
        }
        wireguardBusy = true
        isBusy = true
        defer {
            wireguardBusy = false
            isBusy = false
        }
        do {
            guard let service else {
                throw FreesideError.unreachable("Kein lokales Binary gefunden.")
            }
            _ = try await service.saveWireguardConfig(update)
            wireguardMessage = "Remote-Zugang gespeichert – Server wird neu gestartet …"
            wireguardError = nil
            _ = try await service.restart()
            await loadState()
            if isRunning { await reloadWireguardConfig() }
            wireguardMessage = successMessage
            return true
        } catch {
            wireguardError = error.localizedDescription
            wireguardMessage = nil
            return false
        }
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

    // MARK: - Public endpoint (derived from public IP)

    /// `<public-ip>:<listenPort>` shown in the app and written to
    /// `wireguard.endpoint` for generated peer profiles.
    var publicEndpoint: String? {
        guard let ip = publicIP ?? ddnsStatus?.currentIp, !ip.isEmpty,
              let port = wireguardConfig?.listenPort
        else { return nil }
        return PublicEndpoint.hostPort(ip: ip, port: port)
    }

    /// Detects the public IP through the configured `ddns.ipCheckUrl` (via the
    /// local server's check endpoint) without changing the configuration.
    @discardableResult
    func detectPublicIP() async -> String? {
        let profile = localServerProfile
        if ddnsInfo == nil {
            await loadDdnsInfo()
        }
        do {
            let info = try await client.ddnsCheck(for: profile)
            guard !Task.isCancelled else { return nil }
            ddnsInfo = info
            ddnsStatus = info.status ?? ddnsStatus
            ddnsError = nil
            if let ip = ddnsStatus?.currentIp?.trimmingCharacters(in: .whitespacesAndNewlines),
               !ip.isEmpty {
                publicIP = ip
                publicIPError = nil
                return ip
            }
            publicIPError = "Öffentliche IP konnte nicht ermittelt werden."
            return nil
        } catch {
            guard !Task.isCancelled else { return nil }
            publicIPError = error.localizedDescription
            return nil
        }
    }

    /// Detects the public IP and adopts it as `wireguard.endpoint` so peer
    /// profiles are generated with the public address. Saves only when the
    /// endpoint actually changes.
    func refreshPublicEndpoint() async {
        guard canManage, isRunning, !wireguardBusy, !isBusy, !publicIPBusy else { return }
        publicIPBusy = true
        defer { publicIPBusy = false }
        guard await detectPublicIP() != nil else { return }
        guard let config = wireguardConfig,
              let endpoint = publicEndpoint,
              config.endpoint != endpoint
        else { return }
        let update = WireguardConfigUpdate(
            enabled: config.enabled,
            bind: config.bind,
            port: config.port,
            allowedCidrs: config.allowedCidrs,
            interface: config.interface,
            listenPort: config.listenPort,
            serverAddress: config.serverAddress,
            endpoint: endpoint,
            presharedKey: config.presharedKey,
            wireguardAdminEnabled: config.wireguardAdminEnabled
        )
        _ = await saveWireguardConfig(
            update,
            successMessage: "Endpoint auf öffentliche IP \(endpoint) gesetzt – Server neu gestartet."
        )
    }

    /// Toggles remote access as one user action: enabling installs or updates
    /// the helper and tools when needed, starts the server and applies the
    /// remote-access configuration; disabling stops the tunnel and listener.
    @discardableResult
    func setRemoteAccess(_ enabled: Bool) async -> Bool {
        guard canManage else {
            wireguardError = "Der lokale Server läuft unter einem anderen Benutzer und kann hier nicht verwaltet werden."
            return false
        }
        guard let service else {
            wireguardError = "Kein lokales Binary gefunden."
            return false
        }
        wireguardBusy = true
        isBusy = true
        wireguardError = nil
        wireguardMessage = nil
        defer {
            wireguardBusy = false
            isBusy = false
        }
        do {
            if enabled {
                return try await enableRemoteAccess(service)
            }
            return try await disableRemoteAccess(service)
        } catch {
            wireguardError = error.localizedDescription
            wireguardMessage = nil
            await loadState()
            return false
        }
    }

    private func enableRemoteAccess(_ service: LocalService) async throws -> Bool {
        guard let helperBinary = service.helperBinary else {
            throw FreesideError.configuration("Kein trusted WireGuard-Helper-Binary verfügbar.")
        }
        // 1./2. Install or update the root helper and bundled tools when missing
        // or outdated. The helper requests administrator privileges once.
        if WireguardHelperInstallation.needsInstall(binary: helperBinary) {
            wireguardMessage = "WireGuard wird installiert …"
            _ = try await service.installWireguardHelper()
            await loadState()
        }
        // 3. Start the local server when needed.
        guard isInstalled else {
            throw FreesideError.unreachable("Der lokale Server ist nicht installiert.")
        }
        if !isRunning {
            wireguardMessage = "Lokaler Server wird gestartet …"
            _ = try await service.start()
            await loadState()
        }
        guard isRunning else {
            throw FreesideError.unreachable("Der lokale Server konnte nicht gestartet werden.")
        }
        // 4. Apply the remote-access configuration and restart the server so
        // the WireGuard listener and tunnel helper pick it up.
        await reloadWireguardConfig()
        if wireguardConfig == nil {
            throw FreesideError.unreachable(wireguardError ?? "WireGuard-Konfiguration nicht verfügbar.")
        }
        let detectedIP = await detectPublicIP()
        let endpoint = detectedIP.map {
            PublicEndpoint.hostPort(ip: $0, port: wireguardConfig?.listenPort ?? 51820)
        }
        wireguardMessage = "Remote-Zugang wird aktiviert …"
        _ = try await service.saveWireguardConfig(wireguardUpdate(enabled: true, endpoint: endpoint))
        _ = try await service.restart()
        await loadState()
        if isRunning { await reloadWireguardConfig() }
        if let error = wireguardConfig?.helperError, !error.isEmpty {
            wireguardError = error
            wireguardMessage = nil
            return true
        }
        wireguardError = nil
        wireguardMessage = "Remote-Zugang ist aktiviert."
        return true
    }

    private func disableRemoteAccess(_ service: LocalService) async throws -> Bool {
        guard isInstalled else {
            throw FreesideError.unreachable("Der lokale Server ist nicht installiert.")
        }
        let wasRunning = isRunning
        if !isRunning {
            wireguardMessage = "Lokaler Server wird gestartet …"
            _ = try await service.start()
            await loadState()
        }
        guard isRunning else {
            throw FreesideError.unreachable("Der lokale Server konnte nicht gestartet werden.")
        }
        await reloadWireguardConfig()
        wireguardMessage = "Remote-Zugang wird deaktiviert …"
        _ = try await service.saveWireguardConfig(wireguardUpdate(enabled: false))
        _ = try await service.restart()
        await loadState()
        if isRunning { await reloadWireguardConfig() }
        if !wasRunning {
            _ = try? await service.stop()
            await loadState()
        }
        wireguardError = nil
        wireguardMessage = "Remote-Zugang ist deaktiviert."
        return true
    }

    private func wireguardUpdate(enabled: Bool, endpoint: String? = nil) -> WireguardConfigUpdate {
        if let config = wireguardConfig {
            return WireguardConfigUpdate(
                enabled: enabled,
                bind: config.bind,
                port: config.port,
                allowedCidrs: config.allowedCidrs,
                interface: config.interface,
                listenPort: config.listenPort,
                serverAddress: config.serverAddress,
                endpoint: endpoint ?? config.endpoint,
                presharedKey: config.presharedKey,
                wireguardAdminEnabled: config.wireguardAdminEnabled
            )
        }
        return WireguardConfigUpdate(
            enabled: enabled,
            bind: "0.0.0.0",
            port: 8080,
            allowedCidrs: ["10.77.0.0/24"],
            interface: "utun7",
            listenPort: 51820,
            serverAddress: "10.77.0.1/24",
            endpoint: endpoint,
            presharedKey: true,
            wireguardAdminEnabled: true
        )
    }

    func installWireguardHelper() async {
        guard let service, canManage else {
            wireguardError = "Kein lokales Binary gefunden."
            return
        }
        wireguardBusy = true
        isBusy = true
        defer {
            wireguardBusy = false
            isBusy = false
        }
        do {
            wireguardMessage = try await service.installWireguardHelper()
            wireguardError = nil
            if isRunning {
                _ = try await service.restart()
            }
            await loadState()
            if isRunning { await reloadWireguardConfig() }
        } catch {
            wireguardError = error.localizedDescription
            wireguardMessage = nil
        }
    }

    func removeWireguardHelper() async {
        guard let service, canManage else { return }
        wireguardBusy = true
        isBusy = true
        defer {
            wireguardBusy = false
            isBusy = false
        }
        do {
            wireguardMessage = try await service.uninstallWireguardHelper()
            wireguardError = nil
            await loadState()
            if isRunning { await reloadWireguardConfig() }
        } catch {
            wireguardError = error.localizedDescription
            wireguardMessage = nil
        }
    }

    // MARK: - WireGuard client mode

    var clientModeActive: Bool {
        helperTunnel?.mode == "client" && helperTunnel?.running == true
    }

    var activeClientProfileID: UUID? {
        guard clientModeActive, let raw = helperTunnel?.clientId else { return nil }
        return UUID(uuidString: raw)
    }

    var helperInstalled: Bool {
        guard let helperBinary = service?.helperBinary else { return false }
        return !WireguardHelperInstallation.needsInstall(binary: helperBinary)
    }

    func refreshHelperTunnelStatus() async {
        guard let service, canManage else {
            helperTunnel = nil
            return
        }
        helperTunnel = try? await service.helperTunnelStatus()
    }

    private func ensureHelperReady(_ service: LocalService) async throws {
        guard let helperBinary = service.helperBinary else {
            throw FreesideError.configuration("Kein trusted WireGuard-Helper-Binary verfügbar.")
        }
        var ready = !WireguardHelperInstallation.needsInstall(binary: helperBinary)
        if ready {
            do {
                _ = try await service.helperTunnelStatus()
            } catch {
                ready = false
            }
        }
        if !ready {
            _ = try await service.installWireguardHelper()
        }
    }

    @discardableResult
    func applyClientTunnel(profileID: UUID, request: WireguardClientTunnelRequest) async -> Bool {
        guard canManage, let service else {
            clientTunnelError = "Die WireGuard-Konfiguration kann nicht verwaltet werden."
            return false
        }
        wireguardBusy = true
        defer { wireguardBusy = false }
        clientTunnelError = nil
        clientTunnelMessage = nil
        do {
            try await ensureHelperReady(service)
            _ = try await service.applyClientTunnel(request)
            await refreshHelperTunnelStatus()
            if clientModeActive && activeClientProfileID == profileID {
                clientTunnelMessage = "WireGuard-Client-Tunnel ist aktiv."
                return true
            }
            clientTunnelError = "Der WireGuard-Client-Tunnel wurde nicht aktiv."
            return false
        } catch {
            clientTunnelError = error.localizedDescription
            await refreshHelperTunnelStatus()
            return false
        }
    }

    @discardableResult
    func stopClientTunnel(id: UUID) async -> Bool {
        guard let service else { return false }
        wireguardBusy = true
        defer { wireguardBusy = false }
        clientTunnelError = nil
        do {
            _ = try await service.stopClientTunnel(id: id)
            await refreshHelperTunnelStatus()
            clientTunnelMessage = nil
            return true
        } catch {
            // A helper that is not installed has no active client tunnel.
            if clientModeActive {
                clientTunnelError = error.localizedDescription
            }
            await refreshHelperTunnelStatus()
            return !clientModeActive
        }
    }

    private var configFileWireguardEnabled: Bool {
        guard let data = try? Data(contentsOf: configURL),
              let object = try? JSONSerialization.jsonObject(with: data),
              let root = object as? [String: Any],
              let wg = root["wireguard"] as? [String: Any]
        else { return false }
        return wg["enabled"] as? Bool == true
    }

    /// Stops the server tunnel/listener and clears `wireguard.enabled` when
    /// needed. Used by the explicit Server -> Client/Aus role switches.
    @discardableResult
    func deactivateServerMode() async -> Bool {
        if wireguardConfig?.enabled == true {
            return await setRemoteAccess(false)
        }
        guard let service else { return true }
        if configFileWireguardEnabled {
            do {
                _ = try await service.setWireguardEnabledInConfig(false)
                if isRunning {
                    _ = try await service.restart()
                    await loadState()
                }
            } catch {
                wireguardError = error.localizedDescription
                return false
            }
        }
        if helperTunnel?.mode == "server" && helperTunnel?.running == true {
            do {
                _ = try await service.helperStopServerTunnel()
                await refreshHelperTunnelStatus()
            } catch {
                wireguardError = error.localizedDescription
                return false
            }
        }
        return true
    }

    private func stopServerTunnelForClient() async -> Bool {
        await deactivateServerMode()
    }

    /// Explicit role switch to client mode: disable a running server tunnel
    /// (and local WireGuard listener config) first, then apply the client.
    @discardableResult
    func activateClientMode(profileID: UUID, request: WireguardClientTunnelRequest) async -> Bool {
        guard canManage else {
            clientTunnelError = "Der lokale Server läuft unter einem anderen Benutzer."
            return false
        }
        await refreshHelperTunnelStatus()
        guard await stopServerTunnelForClient() else {
            if clientTunnelError == nil {
                clientTunnelError = wireguardError ?? "Server-Tunnel konnte nicht beendet werden."
            }
            return false
        }
        return await applyClientTunnel(profileID: profileID, request: request)
    }

    /// Explicit role switch back to server mode: stop any client tunnel, then
    /// enable the existing server remote access.
    @discardableResult
    func activateServerMode() async -> Bool {
        if let active = activeClientProfileID {
            guard await stopClientTunnel(id: active) else { return false }
        } else if helperTunnel?.mode == "client", let service {
            // Stop a client tunnel even if its status was stale/mismatched.
            if let raw = helperTunnel?.clientId, let id = UUID(uuidString: raw) {
                _ = try? await service.stopClientTunnel(id: id)
            }
            await refreshHelperTunnelStatus()
        }
        clientTunnelError = nil
        clientTunnelMessage = nil
        return await setRemoteAccess(true)
    }

    @discardableResult
    func deactivateClientMode() async -> Bool {
        guard let active = activeClientProfileID else {
            await refreshHelperTunnelStatus()
            return true
        }
        return await stopClientTunnel(id: active)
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
