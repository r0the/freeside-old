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
    @Published var ddnsInfo: DdnsInfo?
    @Published var ddnsStatus: DdnsStatus?
    @Published var ddnsError: String?
    @Published var ddnsBusy = false
    @Published var dependencies: DependencyStatus?
    @Published var wireguardPeers: [WireguardPeer] = []
    @Published var wireguardError: String?
    @Published var wireguardBusy = false
    @Published var profileError: String?
    @Published var wireguardClientProfileID: UUID?

    let localServer = LocalServerViewModel()
    private let client = FreesideClient()
    private let storeURL: URL
    private let secretStore: any SecretStore
    private var pollTask: Task<Void, Never>?
    private var logInstanceId: Int?
    private var logLastSeq: Int64 = 0
    private static let clientProfileDefaultsKey = "wireguardClientProfileID"

    init(
        storeURL: URL = ProfileStore.defaultFileURL,
        secretStore: any SecretStore = KeychainSecretStore(),
        userDefaults: UserDefaults = .standard
    ) {
        self.storeURL = storeURL
        self.secretStore = secretStore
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
        guard let data = try secretStore.load(account: profileID.uuidString) else {
            throw FreesideError.configuration(
                "Das WireGuard-Profil für diesen Anbieter fehlt in der Keychain.")
        }
        return try TunnelProfile.decode(fromJSON: String(decoding: data, as: UTF8.self))
    }

    var selectedProfile: ServerProfile? {
        profiles.first { $0.id == selectedProfileID }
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
        ddnsInfo = nil
        ddnsStatus = nil
        ddnsError = nil
        ddnsBusy = false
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
        guard let profile = selectedProfile else { return }
        let profileID = profile.id
        do {
            let nextHealth = try await client.health(for: profile)
            let nextStatus = try await client.status(for: profile, range: apiRange)
            // Discard responses that arrive after the user switched profiles.
            guard selectedProfileID == profileID, !Task.isCancelled else { return }
            health = nextHealth
            status = nextStatus
            ddnsStatus = nextStatus.ddns ?? ddnsStatus
            dependencies = nextStatus.dependencies ?? dependencies
            statusUpdatedAt = Date()
            errorMessage = nil
            if let instance = nextStatus.splashLog?.instanceId, instance != logInstanceId {
                resetLog()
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
                    logLastSeq = page.nextAfter ?? logLastSeq
                }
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

    func loadDdnsInfo() async {        guard let profile = selectedProfile else { return }
        let profileID = profile.id
        do {
            let info = try await client.ddns(for: profile)
            guard selectedProfileID == profileID, !Task.isCancelled else { return }
            ddnsInfo = info
            ddnsStatus = info.status ?? ddnsStatus
            ddnsError = nil
        } catch {
            guard selectedProfileID == profileID, !Task.isCancelled else { return }
            ddnsError = error.localizedDescription
        }
    }

    @discardableResult
    func saveDdns(_ update: DdnsConfigUpdate) async -> Bool {
        guard let profile = selectedProfile else { return false }
        let profileID = profile.id
        ddnsBusy = true
        defer {
            if selectedProfileID == profileID { ddnsBusy = false }
        }
        guard profile.kind == .local else {
            ddnsError = "Die DynDNS-Konfiguration kann nur für den lokalen Server geändert werden."
            return false
        }
        do {
            _ = try await localServer.saveDdnsConfig(update)
            var latest: DdnsInfo?
            for _ in 0..<15 {
                try? await Task.sleep(nanoseconds: 200_000_000)
                guard selectedProfileID == profileID, !Task.isCancelled else { return false }
                if let info = try? await client.ddns(for: profile) {
                    latest = info
                    if Self.ddnsInfo(info, matches: update) { break }
                }
            }
            guard selectedProfileID == profileID, !Task.isCancelled else { return false }
            if let latest {
                ddnsInfo = latest
                ddnsStatus = latest.status ?? ddnsStatus
            }
            ddnsError = nil
            return true
        } catch {
            guard selectedProfileID == profileID, !Task.isCancelled else { return false }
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
        guard let profile = selectedProfile else { return }
        let profileID = profile.id
        guard profile.kind == .local else {
            ddnsError = "DDNS-Aktionen sind nur für den lokalen Server verfügbar."
            return
        }
        ddnsBusy = true
        defer {
            if selectedProfileID == profileID { ddnsBusy = false }
        }
        do {
            let info = try await client.ddnsCheck(for: profile)
            guard selectedProfileID == profileID, !Task.isCancelled else { return }
            ddnsInfo = info
            ddnsStatus = info.status ?? ddnsStatus
            ddnsError = nil
        } catch {
            guard selectedProfileID == profileID, !Task.isCancelled else { return }
            ddnsError = error.localizedDescription
        }
    }

    func updateDdnsNow(force: Bool = true) async {
        guard let profile = selectedProfile else { return }
        let profileID = profile.id
        guard profile.kind == .local else {
            ddnsError = "DDNS-Aktionen sind nur für den lokalen Server verfügbar."
            return
        }
        ddnsBusy = true
        defer {
            if selectedProfileID == profileID { ddnsBusy = false }
        }
        do {
            let info = try await client.ddnsUpdate(for: profile, force: force)
            guard selectedProfileID == profileID, !Task.isCancelled else { return }
            ddnsInfo = info
            ddnsStatus = info.status ?? ddnsStatus
            ddnsError = nil
        } catch {
            guard selectedProfileID == profileID, !Task.isCancelled else { return }
            ddnsError = error.localizedDescription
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
    func addProfile(name: String, baseURL: String, tunnelProfile: TunnelProfile? = nil) -> Bool {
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
        let profile = ServerProfile(
            name: trimmedName, baseURL: trimmedURL, kind: .remote, wireguard: info)
        guard !trimmedName.isEmpty, profile.normalizedBaseURL != nil else {
            profileError = "Name oder Basis-URL ist ungültig."
            return false
        }
        if let tunnelProfile {
            do {
                try secretStore.save(try tunnelProfile.encodedJSON(), account: profile.id.uuidString)
            } catch {
                profileError = "WireGuard-Profil konnte nicht in der Keychain gespeichert werden: \(error.localizedDescription)"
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
        if wasWireguard {
            try? secretStore.delete(account: id.uuidString)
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
