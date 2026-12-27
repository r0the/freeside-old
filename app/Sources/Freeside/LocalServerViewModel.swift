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
        return ServerProfile(name: "Lokaler Server", baseURL: "http://\(host):\(port)", kind: .local)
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
    func saveWireguardConfig(_ update: WireguardConfigUpdate) async -> Bool {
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
            let saved = try await client.updateWireguardConfig(
                for: localServerProfile, update: update)
            wireguardConfig = saved
            wireguardMessage = "Remote-Zugang gespeichert – Server wird neu gestartet …"
            wireguardError = nil
            _ = try await service?.restart()
            await loadState()
            if isRunning { await reloadWireguardConfig() }
            wireguardMessage = "Remote-Zugang gespeichert und Server neu gestartet."
            return true
        } catch {
            wireguardError = error.localizedDescription
            wireguardMessage = nil
            return false
        }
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
