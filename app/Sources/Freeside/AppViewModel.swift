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

    let localServer = LocalServerViewModel()
    private let client = FreesideClient()
    private let storeURL: URL
    private var pollTask: Task<Void, Never>?
    private var logInstanceId: Int?
    private var logLastSeq: Int64 = 0

    init(storeURL: URL = ProfileStore.defaultFileURL) {
        self.storeURL = storeURL
        let loaded = (try? ProfileStore.load(from: storeURL)) ?? [.localDefault]
        profiles = loaded
        selectedProfileID = loaded.first?.id
        startPolling()
    }

    var selectedProfile: ServerProfile? {
        profiles.first { $0.id == selectedProfileID }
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
        do {
            let info = try await client.updateDdns(for: profile, update: update)
            guard selectedProfileID == profileID, !Task.isCancelled else { return false }
            ddnsInfo = info
            ddnsStatus = info.status ?? ddnsStatus
            ddnsError = nil
            return true
        } catch {
            guard selectedProfileID == profileID, !Task.isCancelled else { return false }
            ddnsError = error.localizedDescription
            return false
        }
    }

    func checkDdns() async {
        guard let profile = selectedProfile else { return }
        let profileID = profile.id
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

    // MARK: - WireGuard peers

    func loadWireguardPeers() async {
        guard let profile = selectedProfile else { return }
        let profileID = profile.id
        do {
            let peers = try await client.wireguardPeers(for: profile)
            guard selectedProfileID == profileID, !Task.isCancelled else { return }
            wireguardPeers = peers
            wireguardError = nil
        } catch {
            guard selectedProfileID == profileID, !Task.isCancelled else { return }
            wireguardError = error.localizedDescription
        }
    }

    @discardableResult
    func createWireguardPeer(
        name: String, note: String?, presharedKey: Bool?
    ) async -> WireguardPeer? {
        guard let profile = selectedProfile else { return nil }
        let profileID = profile.id
        wireguardBusy = true
        defer {
            if selectedProfileID == profileID { wireguardBusy = false }
        }
        do {
            let enrollment = try await client.createWireguardPeer(
                for: profile,
                request: WireguardPeerCreateRequest(
                    name: name, note: note, presharedKey: presharedKey))
            guard selectedProfileID == profileID, !Task.isCancelled else { return nil }
            wireguardError = nil
            await loadWireguardPeers()
            return enrollment.peer
        } catch {
            guard selectedProfileID == profileID, !Task.isCancelled else { return nil }
            wireguardError = error.localizedDescription
            return nil
        }
    }

    @discardableResult
    func rotateWireguardPeer(name: String) async -> Bool {
        guard let profile = selectedProfile else { return false }
        let profileID = profile.id
        wireguardBusy = true
        defer {
            if selectedProfileID == profileID { wireguardBusy = false }
        }
        do {
            _ = try await client.rotateWireguardPeer(for: profile, name: name)
            guard selectedProfileID == profileID, !Task.isCancelled else { return false }
            wireguardError = nil
            await loadWireguardPeers()
            return true
        } catch {
            guard selectedProfileID == profileID, !Task.isCancelled else { return false }
            wireguardError = error.localizedDescription
            return false
        }
    }

    func deleteWireguardPeer(name: String) async {
        guard let profile = selectedProfile else { return }
        let profileID = profile.id
        wireguardBusy = true
        defer {
            if selectedProfileID == profileID { wireguardBusy = false }
        }
        do {
            _ = try await client.deleteWireguardPeer(for: profile, name: name)
            guard selectedProfileID == profileID, !Task.isCancelled else { return }
            wireguardError = nil
            await loadWireguardPeers()
        } catch {
            guard selectedProfileID == profileID, !Task.isCancelled else { return }
            wireguardError = error.localizedDescription
        }
    }

    func loadWireguardQR(name: String) async -> Data? {
        guard let profile = selectedProfile else { return nil }
        let profileID = profile.id
        do {
            let data = try await client.wireguardPeerQR(for: profile, name: name)
            guard selectedProfileID == profileID, !Task.isCancelled else { return nil }
            wireguardError = nil
            return data
        } catch {
            guard selectedProfileID == profileID, !Task.isCancelled else { return nil }
            wireguardError = error.localizedDescription
            return nil
        }
    }

    @discardableResult
    func addProfile(name: String, baseURL: String) -> Bool {
        let trimmedName = name.trimmingCharacters(in: .whitespacesAndNewlines)
        let trimmedURL = baseURL.trimmingCharacters(in: .whitespacesAndNewlines)
        let profile = ServerProfile(name: trimmedName, baseURL: trimmedURL, kind: .remote)
        guard !trimmedName.isEmpty, profile.normalizedBaseURL != nil else { return false }
        profiles.append(profile)
        persist()
        selectProfile(profile.id)
        return true
    }

    func deleteProfile(_ id: UUID) {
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
