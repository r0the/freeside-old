import Foundation
import Testing
@testable import FreesideCore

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

@Test func managementTokenStoreRoundTripsAndDeletes() throws {
    let store = ManagementTokenStore(store: MemorySecretStore())
    let id = UUID()
    try store.save("  secret-token\n", for: id)
    #expect(try store.load(for: id) == "secret-token")
    try store.delete(for: id)
    #expect(try store.load(for: id) == nil)
}
