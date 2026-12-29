import Foundation

/// Canonical `freeside-tunnel` v1 profile as exported by a Freeside server
/// for one peer. Contains the peer private key and optional preshared key;
/// store it only in the Keychain, never in `profiles.json` or logs.
public struct TunnelProfile: Codable, Sendable, Equatable {
    public var format: String
    public var version: Int
    public var server: TunnelServer
    public var peer: TunnelPeer
    public var api: TunnelApi

    public init(format: String, version: Int, server: TunnelServer, peer: TunnelPeer, api: TunnelApi) {
        self.format = format
        self.version = version
        self.server = server
        self.peer = peer
        self.api = api
    }

    public static let formatName = "freeside-tunnel"
    public static let supportedVersion = 1

    public static func decode(fromJSON text: String) throws -> TunnelProfile {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else {
            throw FreesideError.configuration("Kein WireGuard-JSON eingefügt.")
        }
        let profile: TunnelProfile
        do {
            let data = Data(trimmed.utf8)
            profile = try JSONDecoder().decode(TunnelProfile.self, from: data)
        } catch {
            throw FreesideError.configuration(
                "WireGuard-JSON konnte nicht gelesen werden: \(error.localizedDescription)")
        }
        try profile.validate()
        return profile
    }

    public func encodedJSON() throws -> Data {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
        return try encoder.encode(self)
    }

    public func validate() throws {
        guard format == Self.formatName else {
            throw FreesideError.configuration(
                "Unbekanntes Tunnelprofil-Format '\(format)' (erwartet '\(Self.formatName)').")
        }
        guard version == Self.supportedVersion else {
            throw FreesideError.configuration(
                "Nicht unterstützte Tunnelprofil-Version \(version) (erwartet \(Self.supportedVersion)).")
        }
        try Self.validateKey(server.publicKey, label: "server.publicKey")
        try Self.validateEndpoint(server.endpoint)
        if let psk = server.presharedKey {
            try Self.validateKey(psk, label: "server.presharedKey")
        }
        guard !server.allowedIps.isEmpty else {
            throw FreesideError.configuration("server.allowedIps darf nicht leer sein.")
        }
        for cidr in server.allowedIps {
            try Self.validateCIDR(cidr, label: "server.allowedIps")
        }
        try Self.validateKey(peer.privateKey, label: "peer.privateKey")
        try Self.validatePeerAddress(peer.address)
        guard peer.mtu >= 576, peer.mtu <= 65_535 else {
            throw FreesideError.configuration("peer.mtu ist ungültig.")
        }
        guard peer.keepalive <= 65_535 else {
            throw FreesideError.configuration("peer.keepalive ist ungültig.")
        }
        if let dns = peer.dns?.trimmingCharacters(in: .whitespacesAndNewlines), !dns.isEmpty {
            throw FreesideError.configuration(
                "DNS-Einträge werden im WireGuard-Client-Modus nicht unterstützt.")
        }
        try Self.validateURL(api.baseUrl, label: "api.baseUrl")
        try Self.validateURL(api.statusUrl, label: "api.statusUrl")
        guard apiBaseURL != nil else {
            throw FreesideError.configuration("api.statusUrl enthält keine gültige Basis-URL.")
        }
    }

    /// Base URL of the remote Freeside server derived from `api.statusUrl`.
    public var apiBaseURL: String? {
        guard let components = URLComponents(string: api.statusUrl),
              let scheme = components.scheme?.lowercased(),
              scheme == "http" || scheme == "https",
              let host = components.host, !host.isEmpty
        else { return nil }
        let hostPart = host.contains(":") ? "[\(host)]" : host
        if let port = components.port {
            return "\(scheme)://\(hostPart):\(port)"
        }
        return "\(scheme)://\(hostPart)"
    }

    public var summary: WireguardProfileInfo? {
        guard let baseURL = apiBaseURL else { return nil }
        return WireguardProfileInfo(
            endpoint: server.endpoint,
            peerAddress: peer.address,
            allowedIps: server.allowedIps,
            apiBaseURL: baseURL
        )
    }

    public func clientTunnelRequest(profileID: UUID) throws -> WireguardClientTunnelRequest {
        try validate()
        return WireguardClientTunnelRequest(
            id: profileID.uuidString,
            address: peer.address,
            mtu: peer.mtu,
            privateKey: peer.privateKey,
            publicKey: server.publicKey,
            presharedKey: server.presharedKey,
            endpoint: server.endpoint,
            allowedIps: server.allowedIps,
            keepalive: peer.keepalive
        )
    }

    private static func validateKey(_ value: String, label: String) throws {
        let trimmed = value.trimmingCharacters(in: .whitespacesAndNewlines)
        var padded = trimmed
        let remainder = padded.count % 4
        if remainder != 0 { padded += String(repeating: "=", count: 4 - remainder) }
        guard let data = Data(base64Encoded: padded), data.count == 32 else {
            throw FreesideError.configuration("\(label) ist kein gültiger 32-Byte-Schlüssel.")
        }
    }

    private static func validateEndpoint(_ value: String) throws {
        let trimmed = value.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, !trimmed.contains(where: \.isWhitespace),
              let colon = trimmed.lastIndex(of: ":"),
              colon != trimmed.startIndex
        else {
            throw FreesideError.configuration("server.endpoint muss host:port sein.")
        }
        let host = trimmed[..<colon].trimmingCharacters(in: CharacterSet(charactersIn: "[]"))
        let portText = trimmed[trimmed.index(after: colon)...]
        guard !host.isEmpty, let port = Int(portText), port >= 1, port <= 65_535 else {
            throw FreesideError.configuration("server.endpoint ist ungültig: \(value)")
        }
    }

    private static func validatePeerAddress(_ value: String) throws {
        let parts = value.trimmingCharacters(in: .whitespacesAndNewlines).split(separator: "/")
        guard parts.count == 2, parts[1] == "32", isValidIPv4(String(parts[0])) else {
            throw FreesideError.configuration(
                "peer.address muss eine einzelne IPv4-Adresse in /32-Notation sein.")
        }
    }

    private static func validateCIDR(_ value: String, label: String) throws {
        let parts = value.trimmingCharacters(in: .whitespacesAndNewlines).split(separator: "/")
        guard parts.count == 2, isValidIPv4(String(parts[0])),
              let prefix = Int(parts[1]), (16...32).contains(prefix)
        else {
            throw FreesideError.configuration(
                "\(label) muss ein Client-Route zwischen /16 und /32 sein: \(value)"
            )
        }
    }

    private static func isValidIPv4(_ value: String) -> Bool {
        let octets = value.split(separator: ".", omittingEmptySubsequences: false)
        guard octets.count == 4 else { return false }
        return octets.allSatisfy { octet in
            guard let number = Int(octet), (0...255).contains(number) else { return false }
            return String(number) == octet || (octet.count > 1 && octet.first != "0" && String(number) == octet)
        }
    }

    private static func validateURL(_ value: String, label: String) throws {
        guard value.hasPrefix("http://") || value.hasPrefix("https://"),
              let components = URLComponents(string: value),
              let host = components.host, !host.isEmpty
        else {
            throw FreesideError.configuration("\(label) muss eine http(s)-URL sein.")
        }
    }
}

public struct TunnelServer: Codable, Sendable, Equatable {
    public var publicKey: String
    public var endpoint: String
    public var presharedKey: String?
    public var allowedIps: [String]

    public init(publicKey: String, endpoint: String, presharedKey: String?, allowedIps: [String]) {
        self.publicKey = publicKey
        self.endpoint = endpoint
        self.presharedKey = presharedKey
        self.allowedIps = allowedIps
    }
}

public struct TunnelPeer: Codable, Sendable, Equatable {
    public var privateKey: String
    public var address: String
    public var dns: String?
    public var mtu: Int
    public var keepalive: Int

    public init(privateKey: String, address: String, dns: String?, mtu: Int, keepalive: Int) {
        self.privateKey = privateKey
        self.address = address
        self.dns = dns
        self.mtu = mtu
        self.keepalive = keepalive
    }
}

public struct TunnelApi: Codable, Sendable, Equatable {
    public var baseUrl: String
    public var statusUrl: String

    public init(baseUrl: String, statusUrl: String) {
        self.baseUrl = baseUrl
        self.statusUrl = statusUrl
    }
}

/// Request sent (via stdin) to `freeside wireguard-helper client-apply`.
public struct WireguardClientTunnelRequest: Encodable, Sendable, Equatable {
    public var id: String
    public var address: String
    public var mtu: Int
    public var privateKey: String
    public var publicKey: String
    public var presharedKey: String?
    public var endpoint: String
    public var allowedIps: [String]
    public var keepalive: Int

    public init(
        id: String,
        address: String,
        mtu: Int,
        privateKey: String,
        publicKey: String,
        presharedKey: String?,
        endpoint: String,
        allowedIps: [String],
        keepalive: Int
    ) {
        self.id = id
        self.address = address
        self.mtu = mtu
        self.privateKey = privateKey
        self.publicKey = publicKey
        self.presharedKey = presharedKey
        self.endpoint = endpoint
        self.allowedIps = allowedIps
        self.keepalive = keepalive
    }
}

/// Non-secret WireGuard summary stored in `profiles.json`.
public struct WireguardProfileInfo: Codable, Sendable, Hashable {
    public var endpoint: String
    public var peerAddress: String
    public var allowedIps: [String]
    public var apiBaseURL: String

    public init(endpoint: String, peerAddress: String, allowedIps: [String], apiBaseURL: String) {
        self.endpoint = endpoint
        self.peerAddress = peerAddress
        self.allowedIps = allowedIps
        self.apiBaseURL = apiBaseURL
    }
}
