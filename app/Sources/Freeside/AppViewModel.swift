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
    @Published var profileError: String?

    let localServer = LocalServerViewModel()
    private let client = FreesideClient()
    private let storeURL: URL
    private let managementTokens: ManagementTokenStore
    private var pollTask: Task<Void, Never>?
    private var logInstanceId: Int?
    private var logLastSeq: Int64 = 0

    init(
        storeURL: URL = ProfileStore.defaultFileURL,
        managementSecretStore: (any SecretStore)? = nil
    ) {
        self.storeURL = storeURL
        let tokenStore: any SecretStore = managementSecretStore
            ?? KeychainSecretStore(service: "dev.freeside.management-token")
        self.managementTokens = ManagementTokenStore(store: tokenStore)
        let loaded = (try? ProfileStore.load(from: storeURL)) ?? [.localDefault]
        profiles = loaded
        selectedProfileID = loaded.first?.id
        startPolling()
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

    /// Stores a management token for the selected remote profile in the
    /// Keychain. Returns a user-facing error message, or nil on success.
    func saveRemoteManagementToken(_ token: String) -> String? {
        guard let profile = remoteProfile else {
            return "Kein Remote-Anbieter konfiguriert."
        }
        let trimmed = token.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else {
            return "Management-Token darf nicht leer sein."
        }
        guard !trimmed.contains(where: \.isWhitespace) else {
            return "Management-Token darf keine Leerzeichen enthalten."
        }
        do {
            try managementTokens.save(trimmed, for: profile.id)
            remoteModelCatalogError = nil
            remoteModelCatalogMessage = nil
            return nil
        } catch {
            return "Management-Token konnte nicht in der Keychain gespeichert werden: \(error.localizedDescription)"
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
        guard remoteModelCatalogCanManage else {
            // Without a management token every admin request would fail with a
            // confusing 401; the view already shows the missing-token hint.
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

    @discardableResult
    func addProfile(
        name: String,
        baseURL: String,
        managementToken: String? = nil
    ) -> Bool {
        profileError = nil
        let trimmedName = name.trimmingCharacters(in: .whitespacesAndNewlines)
        let trimmedURL = baseURL.trimmingCharacters(in: .whitespacesAndNewlines)
        var token = managementToken?.trimmingCharacters(in: .whitespacesAndNewlines)
        if token?.isEmpty == true { token = nil }
        let profile = ServerProfile(
            name: trimmedName, baseURL: trimmedURL, kind: .remote,
            managementToken: token)
        guard !trimmedName.isEmpty, profile.normalizedBaseURL != nil else {
            profileError = "Name oder Basis-URL ist ungültig."
            return false
        }
        if let token {
            do {
                try managementTokens.save(token, for: profile.id)
            } catch {
                profileError = "Management-Token konnte nicht in der Keychain gespeichert werden: \(error.localizedDescription)"
                return false
            }
        }
        profiles.append(profile)
        persist()
        selectProfile(profile.id)
        return true
    }

    func deleteProfile(_ id: UUID) {
        try? managementTokens.delete(for: id)
        profiles.removeAll { $0.id == id }
        if profiles.isEmpty { profiles = [.localDefault] }
        persist()
        if selectedProfileID == id, let next = profiles.first {
            selectProfile(next.id)
        }
    }

    private func persist() {
        try? ProfileStore.save(profiles, to: storeURL)
    }
}
