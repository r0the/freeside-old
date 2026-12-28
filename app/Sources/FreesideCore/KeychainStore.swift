import Foundation
import Security

public enum SecretStoreError: Error, LocalizedError, Sendable {
    case keychain(Int32, String)

    public var errorDescription: String? {
        switch self {
        case .keychain(let status, let operation):
            let message = SecCopyErrorMessageString(status, nil) as String? ?? "Status \(status)"
            return "Keychain (\(operation)): \(message)"
        }
    }
}

/// Small abstraction around profile secret storage so tests can use an
/// in-memory implementation instead of the user's Keychain.
public protocol SecretStore: Sendable {
    func save(_ data: Data, account: String) throws
    func load(account: String) throws -> Data?
    func delete(account: String) throws
}

/// Stores WireGuard profiles (including private/preshared keys) as generic
/// passwords in the user's login Keychain.
public struct KeychainSecretStore: SecretStore, Sendable {
    public let service: String

    public init(service: String = "dev.freeside.wireguard-profile") {
        self.service = service
    }

    public func save(_ data: Data, account: String) throws {
        let query = baseQuery(account: account)
        let deleteStatus = SecItemDelete(query as CFDictionary)
        guard deleteStatus == errSecSuccess || deleteStatus == errSecItemNotFound else {
            throw SecretStoreError.keychain(deleteStatus, "löschen")
        }
        var add = query
        add[kSecValueData as String] = data
        add[kSecAttrAccessible as String] = kSecAttrAccessibleWhenUnlocked
        let status = SecItemAdd(add as CFDictionary, nil)
        guard status == errSecSuccess else {
            throw SecretStoreError.keychain(status, "speichern")
        }
    }

    public func load(account: String) throws -> Data? {
        var query = baseQuery(account: account)
        query[kSecReturnData as String] = true
        query[kSecMatchLimit as String] = kSecMatchLimitOne
        var result: CFTypeRef?
        let status = SecItemCopyMatching(query as CFDictionary, &result)
        if status == errSecItemNotFound { return nil }
        guard status == errSecSuccess else {
            throw SecretStoreError.keychain(status, "lesen")
        }
        return result as? Data
    }

    public func delete(account: String) throws {
        let status = SecItemDelete(baseQuery(account: account) as CFDictionary)
        guard status == errSecSuccess || status == errSecItemNotFound else {
            throw SecretStoreError.keychain(status, "löschen")
        }
    }

    private func baseQuery(account: String) -> [String: Any] {
        [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
        ]
    }
}
