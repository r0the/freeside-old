import Foundation

/// A configured WireGuard-compatible tunnel peer (`GET /v1/proxy/wireguard/peers`).
///
/// The listing never includes private keys or preshared-key material; the
/// private key is only returned in the enrol/rotate response and QR code.
public struct WireguardPeer: Decodable, Sendable, Equatable, Identifiable {
    public var name: String
    public var publicKey: String
    public var allowedIps: [String]
    public var presharedKeySet: Bool?
    public var createdAt: String?
    public var note: String?
    public var hasStoredPrivateKey: Bool?
    public var runtime: WireguardPeerRuntime?

    public var id: String { name }

    /// The first configured address, e.g. `10.77.0.2/32`.
    public var address: String? { allowedIps.first }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        name = try c.decodeIfPresent(String.self, forKey: .name) ?? ""
        publicKey = try c.decodeIfPresent(String.self, forKey: .publicKey) ?? ""
        allowedIps = try c.decodeIfPresent([String].self, forKey: .allowedIps) ?? []
        presharedKeySet = try c.decodeIfPresent(Bool.self, forKey: .presharedKeySet)
        createdAt = try c.decodeIfPresent(String.self, forKey: .createdAt)
        note = try c.decodeIfPresent(String.self, forKey: .note)
        hasStoredPrivateKey = try c.decodeIfPresent(Bool.self, forKey: .hasStoredPrivateKey)
        runtime = try? c.decodeIfPresent(WireguardPeerRuntime.self, forKey: .runtime)
    }

    enum CodingKeys: String, CodingKey {
        case name, publicKey, allowedIps, presharedKeySet
        case createdAt, note, hasStoredPrivateKey, runtime
    }
}

/// Live runtime data from `GET /wireguard/status` (`wg show all dump`).
public struct WireguardPeerRuntime: Decodable, Sendable, Equatable {
    public var interface: String?
    public var endpoint: String?
    public var allowedIps: [String]?
    public var presharedKeySet: Bool?
    public var latestHandshake: UInt64?
    public var latestHandshakeAt: String?
    public var transferRx: UInt64?
    public var transferTx: UInt64?
    public var persistentKeepalive: Int?

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        interface = try c.decodeIfPresent(String.self, forKey: .interface)
        endpoint = try c.decodeIfPresent(String.self, forKey: .endpoint)
        allowedIps = try c.decodeIfPresent([String].self, forKey: .allowedIps)
        presharedKeySet = try c.decodeIfPresent(Bool.self, forKey: .presharedKeySet)
        latestHandshake = try c.decodeIfPresent(UInt64.self, forKey: .latestHandshake)
        latestHandshakeAt = try c.decodeIfPresent(String.self, forKey: .latestHandshakeAt)
        transferRx = try c.decodeIfPresent(UInt64.self, forKey: .transferRx)
        transferTx = try c.decodeIfPresent(UInt64.self, forKey: .transferTx)
        persistentKeepalive = try c.decodeIfPresent(Int.self, forKey: .persistentKeepalive)
    }

    enum CodingKeys: String, CodingKey {
        case interface, endpoint, allowedIps, presharedKeySet
        case latestHandshake, latestHandshakeAt, transferRx, transferTx
        case persistentKeepalive
    }
}

public struct WireguardPeerList: Decodable, Sendable {
    public var endpoint: String?
    public var peers: [WireguardPeer]

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        endpoint = try c.decodeIfPresent(String.self, forKey: .endpoint)
        peers = try c.decodeIfPresent([WireguardPeer].self, forKey: .peers) ?? []
    }

    enum CodingKeys: String, CodingKey { case endpoint, peers }
}

/// Result of `POST /v1/proxy/wireguard/peers` and `.../rotate`.
public struct WireguardEnrollment: Decodable, Sendable {
    public var peer: WireguardPeer
    public var conf: String

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        peer = try c.decode(WireguardPeer.self, forKey: .peer)
        conf = try c.decodeIfPresent(String.self, forKey: .conf) ?? ""
    }

    enum CodingKeys: String, CodingKey { case peer, conf }
}

public struct WireguardPeerCreateRequest: Encodable, Sendable, Equatable {
    public var name: String
    public var note: String?
    public var presharedKey: Bool?

    public init(name: String, note: String? = nil, presharedKey: Bool? = nil) {
        self.name = name
        self.note = note
        self.presharedKey = presharedKey
    }

    enum CodingKeys: String, CodingKey { case name, note, presharedKey }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(name, forKey: .name)
        try c.encodeIfPresent(note, forKey: .note)
        try c.encodeIfPresent(presharedKey, forKey: .presharedKey)
    }
}

public struct WireguardDeleteResponse: Decodable, Sendable {
    public var removed: String

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        removed = try c.decodeIfPresent(String.self, forKey: .removed) ?? ""
    }

    enum CodingKeys: String, CodingKey { case removed }
}
