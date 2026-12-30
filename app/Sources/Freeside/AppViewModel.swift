import Combine
import Foundation
import FreesideCore

@MainActor
final class AppViewModel: ObservableObject {
    @Published var profiles: [ServerProfile]
    @Published var selectedProfileID: UUID?
    @Published var health: HealthResponse?
    @Published var status: ServerStatus?
    @Published var errorMessage: String?
    @Published var statusUpdatedAt: Date?
    @Published var statsRange: String = "session"
    @Published var splashLines: [SplashLogLine] = []
    @Published var splashDroppedLines = 0
    @Published var dependencies: DependencyStatus?
    @Published var remoteModelCatalog: ModelCatalog?
    @Published var remoteModelCatalogError: String?
    @Published var remoteModelCatalogMessage: String?
    @Published var remoteModelCatalogBusy = false
    @Published var wireguardPeers: [WireguardPeer] = []
    @Published var wireguardError: String?
    @Published var wireguardBusy = false
    @Published var profileError: String?
    @Published var wireguardClientProfileID: UUID?

    let localServer = LocalServerViewModel()
    private let client = FreesideClient()
    private let storeURL: URL
    private let profileSecrets: WireguardProfileStore
    private let managementTokens: ManagementTokenStore
    private var pollTask: Task<Void, Never>?
    private var logInstanceId: Int?
    private var logLastSeq: Int64 = 0
    private static let clientProfileDefaultsKey = "wireguardClientProfileID"

    init(
        storeURL: URL = ProfileStore.defaultFileURL,
        secretStore: any SecretStore = KeychainSecretStore(),
        managementSecretStore: (any SecretStore)? = nil,
        userDefaults: UserDefaults = .standard
    ) {
        self.storeURL = storeURL
        self.profileSecrets = WireguardProfileStore(store: secretStore)
        let tokenStore: any SecretStore = managementSecretStore
            ?? KeychainSecretStore(service: "dev.freeside.management-token")
        self.managementTokens = ManagementTokenStore(store: tokenStore)
        let loaded = (try? ProfileStore.load(from: storeURL)) ?? [.localDefault]
        profiles = loaded
        selectedProfileID = loaded.first?.id
        let saved = userDefaults.string(forKey: Self.clientProfileDefaultsKey)
            .flatMap(UUID.init(uuidString:))
        wireguardClientProfileID = loaded.first(where: { $0.id == saved && $0.usesWireguard })?.id
            ?? loaded.first(where: { $0.usesWireguard })?.id
        self.userDefaults = userDefaults
        startPolling()
    }

    private let userDefaults: UserDefaults

    var wireguardProfiles: [ServerProfile] {
        profiles.filter { $0.usesWireguard }
    }

    func selectWireguardClientProfile(_ id: UUID?) {
        wireguardClientProfileID = id
        if let id {
            userDefaults.set(id.uuidString, forKey: Self.clientProfileDefaultsKey)
        } else {
            userDefaults.removeObject(forKey: Self.clientProfileDefaultsKey)
        }
    }

    func loadWireguardTunnelProfile(for profileID: UUID) throws -> TunnelProfile {
        guard let profile = try profileSecrets.load(for: profileID) else {
            throw FreesideError.configuration(
                "Das WireGuard-Profil für diesen Anbieter fehlt in der Keychain.")
        }
        return profile
    }

    private func profileWithManagementToken(_ profile: ServerProfile) -> ServerProfile {
        guard profile.kind == .remote,
              profile.managementToken == nil,
              let token = try? managementTokens.load(for: profile.id),
              !token.isEmpty
        else { return profile }
        var authenticated = profile
        authenticated.managementToken = token
        return authenticated
    }

    var selectedProfile: ServerProfile? {
        profiles.first { $0.id == selectedProfileID }
    }

    /// The single remote profile used by the remote sidebar views. If another
    /// profile is currently selected, fall back to the first remote profile.
    var remoteProfile: ServerProfile? {
        if let selected = selectedProfile, selected.kind == .remote {
            return selected
        }
        return profiles.first { $0.kind == .remote }
    }

    var remoteModelCatalogIsRunning: Bool {
        guard let remoteProfile, selectedProfileID == remoteProfile.id else { return false }
        return status != nil || health != nil
    }

    var remoteModelCatalogCanManage: Bool {
        guard let remoteProfile else { return false }
        if remoteProfile.managementToken != nil { return true }
        guard let token = try? managementTokens.load(for: remoteProfile.id) else { return false }
        return !token.isEmpty
    }

    var isLocalProfile: Bool {
        selectedProfile?.kind == .local
    }

    var connectionState: ConnectionState {
        status != nil || health != nil ? .online : .offline
    }

    var currentModelName: String? { status?.proxy.currentModel }

    private var apiRange: String {
        statsRange == "session" ? "all" : statsRange
    }

    func selectProfile(_ id: UUID) {
        selectedProfileID = id
        health = nil
        status = nil
        dependencies = nil
        remoteModelCatalog = nil
        remoteModelCatalogError = nil
        remoteModelCatalogMessage = nil
        wireguardPeers = []
        wireguardError = nil
        wireguardBusy = false
        errorMessage = nil
        statsRange = "session"
        resetLog()
        startPolling()
    }

    func selectRange(_ range: String) {
        statsRange = range
        Task { await refresh() }
    }

    func startPolling() {
        pollTask?.cancel()
        pollTask = Task { [weak self] in
            guard let self else { return }
            while !Task.isCancelled {
                await self.refresh()
                await self.refreshLog()
                try? await Task.sleep(nanoseconds: 2_000_000_000)
            }
        }
    }

    func refresh() async {
        guard let selected = selectedProfile else { return }
        let profile = profileWithManagementToken(selected)
        let profileID = profile.id
        do {
            let nextHealth = try await client.health(for: profile)
            let nextStatus = try await client.status(for: profile, range: apiRange)
            // Discard responses that arrive after the user switched profiles.
            guard selectedProfileID == profileID, !Task.isCancelled else { return }
            health = nextHealth
            status = nextStatus
            dependencies = nextStatus.dependencies ?? dependencies
            statusUpdatedAt = Date()
            errorMessage = nil
            // Status metadata detects instance changes and dropped-line
            // counters. The endpoint cursor remains authoritative so no lines
            // are skipped by using the status `seq` value.
            if let log = nextStatus.splashLog {
                if let instance = log.instanceId, instance != logInstanceId {
                    resetLog()
                    logInstanceId = instance
                }
                if let dropped = log.droppedLines {
                    splashDroppedLines = max(splashDroppedLines, dropped)
                }
            }
        } catch {
            guard selectedProfileID == profileID, !Task.isCancelled else { return }
            status = nil
            errorMessage = error.localizedDescription
        }
    }

    private func resetLog() {
        logInstanceId = nil
        logLastSeq = 0
        splashLines = []
        splashDroppedLines = 0
    }

    func refreshLog() async {
        guard let profile = selectedProfile, status != nil else { return }
        let profileID = profile.id
        do {
            for _ in 0..<60 {
                let page = try await client.splashLog(for: profile, after: logLastSeq)
                guard selectedProfileID == profileID, !Task.isCancelled else { return }
                if let instance = page.instanceId, instance != logInstanceId {
                    resetLog()
                    logInstanceId = instance
                    continue
                }
                if let instance = page.instanceId, logInstanceId == nil {
                    logInstanceId = instance
                }
                if !page.lines.isEmpty {
                    splashLines.append(contentsOf: page.lines)
                    let maxLines = 5000
                    if splashLines.count > maxLines {
                        let overflow = splashLines.count - maxLines
                        splashLines.removeFirst(overflow)
                        splashDroppedLines += overflow
                    }
                }
                logLastSeq = page.nextAfter ?? logLastSeq
                if let dropped = page.droppedLines, dropped > 0 {
                    splashDroppedLines = max(splashDroppedLines, dropped)
                }
                if page.hasMore != true { break }
            }
        } catch {
            // Log fetching is best effort; status errors are reported in refresh().
        }
    }

    /// Loads the server's runtime dependencies (Splash version, models).
    func loadDependencies() async {
        guard let profile = selectedProfile else { return }
        let profileID = profile.id
        do {
            let deps = try await client.dependencies(for: profile)
            guard selectedProfileID == profileID, !Task.isCancelled else { return }
            dependencies = deps
            errorMessage = nil
        } catch {
            guard selectedProfileID == profileID, !Task.isCancelled else { return }
            errorMessage = error.localizedDescription
        }
    }

    // MARK: - Model catalog (remote server)

    func clearRemoteModelCatalogFeedback() {
        remoteModelCatalogError = nil
        remoteModelCatalogMessage = nil
    }

    func loadRemoteModelCatalog(clearError: Bool = true) async {
        guard let profile = remoteProfile, remoteModelCatalogIsRunning else {
            remoteModelCatalog = nil
            if clearError { remoteModelCatalogError = nil }
            return
        }
        let authenticated = profileWithManagementToken(profile)
        let profileID = profile.id
        do {
            let catalog = try await client.modelCatalog(for: authenticated)
            guard selectedProfileID == profileID, !Task.isCancelled else { return }
            remoteModelCatalog = catalog
            if clearError { remoteModelCatalogError = nil }
        } catch {
            guard selectedProfileID == profileID, !Task.isCancelled else { return }
            remoteModelCatalogError = error.localizedDescription
        }
    }

    func loadRemoteModelPresets() async -> [ModelPreset] {
        guard let profile = remoteProfile,
              remoteModelCatalogIsRunning,
              remoteModelCatalogCanManage
        else { return [] }
        let authenticated = profileWithManagementToken(profile)
        do {
            let response = try await client.modelPresets(for: authenticated)
            return response.models
        } catch {
            return []
        }
    }

    private func performRemoteModelChange(
        _ operation: (ServerProfile) async throws -> String
    ) async -> Bool {
        guard let profile = remoteProfile, remoteModelCatalogIsRunning else {
            remoteModelCatalogError = "Der Remote-Server muss laufen, um Modelle zu verwalten."
            remoteModelCatalogMessage = nil
            return false
        }
        guard remoteModelCatalogCanManage else {
            remoteModelCatalogError = "Für die Remote-Modellverwaltung wird ein Management-Token benötigt."
            remoteModelCatalogMessage = nil
            return false
        }
        remoteModelCatalogBusy = true
        defer { remoteModelCatalogBusy = false }
        let authenticated = profileWithManagementToken(profile)
        let profileID = profile.id
        do {
            let message = try await operation(authenticated)
            guard selectedProfileID == profileID, !Task.isCancelled else { return false }
            remoteModelCatalogMessage = message
            remoteModelCatalogError = nil
            await loadRemoteModelCatalog(clearError: false)
            return true
        } catch {
            guard selectedProfileID == profileID, !Task.isCancelled else { return false }
            remoteModelCatalogError = error.localizedDescription
            remoteModelCatalogMessage = nil
            return false
        }
    }

    @discardableResult
    func addRemoteModel(_ request: ModelAddRequest) async -> Bool {
        await performRemoteModelChange { profile in
            let model = try await self.client.addModel(for: profile, request: request)
            return "Modell \(model.name) hinzugefügt (Key \(model.key))."
        }
    }

    @discardableResult
    func renameRemoteModel(key: String, name: String, aliases: [String]) async -> Bool {
        await performRemoteModelChange { profile in
            let model = try await self.client.renameModel(
                for: profile,
                key: key,
                request: ModelRenameRequest(name: name, aliases: aliases))
            return "Modell \(model.name) aktualisiert (Key \(model.key))."
        }
    }

    @discardableResult
    func setDefaultRemoteModel(key: String) async -> Bool {
        await performRemoteModelChange { profile in
            let model = try await self.client.setDefaultModel(for: profile, key: key)
            return "\(model.name) ist jetzt das Standardmodell."
        }
    }

    @discardableResult
    func removeRemoteModel(key: String, newDefault: String? = nil) async -> Bool {
        await performRemoteModelChange { profile in
            let model = try await self.client.removeModel(
                for: profile, key: key, newDefault: newDefault)
            return "\(model.name) aus dem Katalog entfernt – die Gewichte bleiben erhalten."
        }
    }

    @discardableResult
    func downloadRemoteModel(key: String) async -> Bool {
        await performRemoteModelChange { profile in
            let response = try await self.client.downloadModel(for: profile, model: key)
            let label = response.model ?? key
            return "Download für \(label) gestartet."
        }
    }

    @discardableResult
    func cancelRemoteModelDownload(key: String) async -> Bool {
        await performRemoteModelChange { profile in
            let response = try await self.client.cancelModelDownload(for: profile, model: key)
            let label = response.model ?? key
            return "Download für \(label) wird abgebrochen."
        }
    }

    @discardableResult
    func switchRemoteModel(key: String) async -> Bool {
        await performRemoteModelChange { profile in
            let response = try await self.client.switchModel(for: profile, model: key)
            let label = response.model ?? key
            return "Modell \(label) wird geladen."
        }
    }

    @discardableResult
    func downloadRemoteLora(key: String) async -> Bool {
        await performRemoteModelChange { profile in
            let response = try await self.client.downloadLora(for: profile, model: key)
            return "LoRA \(response.id ?? key) ist verfügbar."
        }
    }

    @discardableResult
    func deleteRemoteModelWeights(key: String) async -> Bool {
        await performRemoteModelChange { profile in
            let result = try await self.client.deleteModelWeights(for: profile, key: key)
            let name = result.name ?? key
            let freed = result.bytesFreed.map { formatByteCount($0) } ?? "0 B"
            return "Gewichte von \(name) gelöscht (\(freed) frei)."
        }
    }

    // MARK: - WireGuard peers (local server only)

    func loadWireguardPeers(for profile: ServerProfile?) async {
        guard let profile else { return }
        do {
            wireguardPeers = try await client.wireguardPeers(for: profile)
            wireguardError = nil
        } catch {
            wireguardError = error.localizedDescription
        }
    }

    @discardableResult
    func createWireguardPeer(
        for profile: ServerProfile?, name: String, note: String?, presharedKey: Bool?
    ) async -> WireguardPeer? {
        guard let profile else { return nil }
        wireguardBusy = true
        defer { wireguardBusy = false }
        do {
            let enrollment = try await client.createWireguardPeer(
                for: profile,
                request: WireguardPeerCreateRequest(
                    name: name, note: note, presharedKey: presharedKey))
            wireguardError = nil
            await loadWireguardPeers(for: profile)
            return enrollment.peer
        } catch {
            wireguardError = error.localizedDescription
            return nil
        }
    }

    @discardableResult
    func rotateWireguardPeer(for profile: ServerProfile?, name: String) async -> Bool {
        guard let profile else { return false }
        wireguardBusy = true
        defer { wireguardBusy = false }
        do {
            _ = try await client.rotateWireguardPeer(for: profile, name: name)
            wireguardError = nil
            await loadWireguardPeers(for: profile)
            return true
        } catch {
            wireguardError = error.localizedDescription
            return false
        }
    }

    func deleteWireguardPeer(for profile: ServerProfile?, name: String) async {
        guard let profile else { return }
        wireguardBusy = true
        defer { wireguardBusy = false }
        do {
            _ = try await client.deleteWireguardPeer(for: profile, name: name)
            wireguardError = nil
            await loadWireguardPeers(for: profile)
        } catch {
            wireguardError = error.localizedDescription
        }
    }

    func loadWireguardQR(for profile: ServerProfile?, name: String) async -> Data? {
        guard let profile else { return nil }
        do {
            let data = try await client.wireguardPeerQR(for: profile, name: name)
            wireguardError = nil
            return data
        } catch {
            wireguardError = error.localizedDescription
            return nil
        }
    }

    func loadWireguardPeerProfileJSON(
        for profile: ServerProfile?, name: String
    ) async -> String? {
        guard let profile else { return nil }
        do {
            let tunnel = try await client.wireguardPeerProfile(for: profile, name: name)
            let data = try tunnel.encodedJSON()
            wireguardError = nil
            return String(decoding: data, as: UTF8.self)
        } catch {
            wireguardError = error.localizedDescription
            return nil
        }
    }

    @discardableResult
    func addProfile(
        name: String,
        baseURL: String,
        tunnelProfile: TunnelProfile? = nil,
        managementToken: String? = nil
    ) -> Bool {
        profileError = nil
        let trimmedName = name.trimmingCharacters(in: .whitespacesAndNewlines)
        var trimmedURL = baseURL.trimmingCharacters(in: .whitespacesAndNewlines)
        var info: WireguardProfileInfo?
        if let tunnelProfile {
            do {
                try tunnelProfile.validate()
                guard let summary = tunnelProfile.summary else {
                    throw FreesideError.configuration("WireGuard-Profil enthält keine gültige API-URL.")
                }
                info = summary
                trimmedURL = summary.apiBaseURL
            } catch {
                profileError = error.localizedDescription
                return false
            }
        }
        var token = managementToken?.trimmingCharacters(in: .whitespacesAndNewlines)
        if token?.isEmpty == true { token = nil }
        let profile = ServerProfile(
            name: trimmedName, baseURL: trimmedURL, kind: .remote, wireguard: info,
            managementToken: token)
        guard !trimmedName.isEmpty, profile.normalizedBaseURL != nil else {
            profileError = "Name oder Basis-URL ist ungültig."
            return false
        }
        if let tunnelProfile {
            do {
                try profileSecrets.save(tunnelProfile, for: profile.id)
            } catch {
                profileError = "WireGuard-Profil konnte nicht in der Keychain gespeichert werden: \(error.localizedDescription)"
                return false
            }
        }
        if let token {
            do {
                try managementTokens.save(token, for: profile.id)
            } catch {
                if tunnelProfile != nil {
                    try? profileSecrets.delete(for: profile.id)
                }
                profileError = "Management-Token konnte nicht in der Keychain gespeichert werden: \(error.localizedDescription)"
                return false
            }
        }
        profiles.append(profile)
        if tunnelProfile != nil && wireguardClientProfileID == nil {
            selectWireguardClientProfile(profile.id)
        }
        persist()
        selectProfile(profile.id)
        return true
    }

    func deleteProfile(_ id: UUID) {
        let wasWireguard = profiles.first(where: { $0.id == id })?.usesWireguard ?? false
        try? managementTokens.delete(for: id)
        if wasWireguard {
            try? profileSecrets.delete(for: id)
            Task { await localServer.stopClientTunnel(id: id) }
        }
        profiles.removeAll { $0.id == id }
        if profiles.isEmpty { profiles = [.localDefault] }
        if wireguardClientProfileID == id {
            selectWireguardClientProfile(profiles.first(where: { $0.usesWireguard })?.id)
        }
        persist()
        if selectedProfileID == id, let next = profiles.first {
            selectProfile(next.id)
        }
    }

    private func persist() {
        try? ProfileStore.save(profiles, to: storeURL)
    }
}
