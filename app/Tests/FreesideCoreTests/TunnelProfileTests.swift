import Foundation
import Testing
@testable import FreesideCore

private func key() -> String {
    Data((0..<32).map { UInt8($0) }).base64EncodedString()
}

private func validProfileJSON() -> String {
    """
    {
      "format": "freeside-tunnel",
      "version": 1,
      "server": {
        "publicKey": "\(key())",
        "endpoint": "freeside.example.com:51820",
        "presharedKey": "\(key())",
        "allowedIps": ["10.77.0.0/24"]
      },
      "peer": {
        "privateKey": "\(key())",
        "address": "10.77.0.5/32",
        "dns": null,
        "mtu": 1420,
        "keepalive": 25
      },
      "api": {
        "baseUrl": "http://10.77.0.1:8080/v1",
        "statusUrl": "http://10.77.0.1:8080/status"
      }
    }
    """
}

@Test func decodesAndValidatesTunnelProfileJSON() throws {
    let profile = try TunnelProfile.decode(fromJSON: validProfileJSON())
    #expect(profile.format == "freeside-tunnel")
    #expect(profile.apiBaseURL == "http://10.77.0.1:8080")
    let summary = try #require(profile.summary)
    #expect(summary.endpoint == "freeside.example.com:51820")
    #expect(summary.peerAddress == "10.77.0.5/32")
    #expect(summary.allowedIps == ["10.77.0.0/24"])
    #expect(summary.apiBaseURL == "http://10.77.0.1:8080")

    let id = UUID()
    let request = try profile.clientTunnelRequest(profileID: id)
    #expect(request.id == id.uuidString)
    #expect(request.address == "10.77.0.5/32")
    #expect(request.mtu == 1420)
    #expect(request.keepalive == 25)
    #expect(request.allowedIps == ["10.77.0.0/24"])

    let data = try profile.encodedJSON()
    let roundTrip = try TunnelProfile.decode(fromJSON: String(decoding: data, as: UTF8.self))
    #expect(roundTrip == profile)
}

@Test func rejectsInvalidTunnelProfiles() {
    #expect(throws: Error.self) {
        _ = try TunnelProfile.decode(fromJSON: validProfileJSON().replacingOccurrences(
            of: "\"freeside-tunnel\"", with: "\"other\""))
    }
    #expect(throws: Error.self) {
        _ = try TunnelProfile.decode(fromJSON: validProfileJSON().replacingOccurrences(
            of: "\"version\": 1", with: "\"version\": 2"))
    }
    #expect(throws: Error.self) {
        _ = try TunnelProfile.decode(fromJSON: validProfileJSON().replacingOccurrences(
            of: "\"address\": \"10.77.0.5/32\"", with: "\"address\": \"10.77.0.5/24\""))
    }
    #expect(throws: Error.self) {
        _ = try TunnelProfile.decode(fromJSON: validProfileJSON().replacingOccurrences(
            of: "\"dns\": null", with: "\"dns\": \"1.1.1.1\""))
    }
    #expect(throws: Error.self) {
        _ = try TunnelProfile.decode(fromJSON: "not json")
    }
    for unsafeRoute in ["0.0.0.0/0", "10.77.0.0/8", "127.0.0.0/8"] {
        #expect(throws: Error.self) {
            _ = try TunnelProfile.decode(
                fromJSON: validProfileJSON().replacingOccurrences(
                    of: "10.77.0.0/24",
                    with: unsafeRoute
                )
            )
        }
    }
}

@Test func profileStoreRoundTripsWireguardMetadataAndLegacyProfiles() throws {
    let dir = FileManager.default.temporaryDirectory
        .appendingPathComponent("freeside-wg-tests-\(UUID().uuidString)")
    let file = dir.appendingPathComponent("profiles.json")
    defer { try? FileManager.default.removeItem(at: dir) }

    let info = WireguardProfileInfo(
        endpoint: "freeside.example.com:51820",
        peerAddress: "10.77.0.5/32",
        allowedIps: ["10.77.0.0/24"],
        apiBaseURL: "http://10.77.0.1:8080"
    )
    let profiles = [
        ServerProfile.localDefault,
        ServerProfile(
            name: "Studio", baseURL: "http://10.77.0.1:8080", kind: .remote, wireguard: info),
    ]
    try ProfileStore.save(profiles, to: file)
    #expect(try ProfileStore.load(from: file) == profiles)

    try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
    let legacy = """
    [{"id":"\(UUID().uuidString)","name":"Alt","baseURL":"http://127.0.0.1:8000","kind":"remote"}]
    """
    try Data(legacy.utf8).write(to: file)
    let loaded = try ProfileStore.load(from: file)
    #expect(loaded.count == 1)
    #expect(loaded[0].wireguard == nil)
    #expect(loaded[0].usesWireguard == false)
}

private final class MemorySecretStore: SecretStore, @unchecked Sendable {
    private let lock = NSLock()
    private var values: [String: Data] = [:]

    func save(_ data: Data, account: String) throws {
        lock.lock()
        defer { lock.unlock() }
        values[account] = data
    }

    func load(account: String) throws -> Data? {
        lock.lock()
        defer { lock.unlock() }
        return values[account]
    }

    func delete(account: String) throws {
        lock.lock()
        defer { lock.unlock() }
        values.removeValue(forKey: account)
    }
}

@Test func profileSecretStoreKeepsProfilesInSecretStore() throws {
    let store = WireguardProfileStore(store: MemorySecretStore())
    let profile = try TunnelProfile.decode(fromJSON: validProfileJSON())
    let id = UUID()
    try store.save(profile, for: id)
    #expect(try store.load(for: id) == profile)
    try store.delete(for: id)
    #expect(try store.load(for: id) == nil)
}

@Test func managementTokenStoreRoundTripsAndDeletes() throws {
    let store = ManagementTokenStore(store: MemorySecretStore())
    let id = UUID()
    try store.save("  secret-token\n", for: id)
    #expect(try store.load(for: id) == "secret-token")
    try store.delete(for: id)
    #expect(try store.load(for: id) == nil)
}
