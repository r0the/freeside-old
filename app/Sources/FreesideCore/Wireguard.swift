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

/// Server-side WireGuard/remote-access configuration managed from the local
/// server view (`GET /v1/proxy/wireguard/config`).
public struct WireguardServerConfig: Decodable, Sendable, Equatable {
    public var enabled: Bool
    public var bind: String
    public var port: Int
    public var allowedCidrs: [String]
    public var interface: String
    public var listenPort: Int
    public var serverAddress: String
    public var endpoint: String?
    public var effectiveEndpoint: String?
    public var ddnsDomain: String?
    public var presharedKey: Bool
    public var wireguardAdminEnabled: Bool
    public var helperInstalled: Bool
    public var helperError: String?
    public var tunnelRunning: Bool
    public var tunnelStatus: String?
    public var configPath: String?

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        enabled = try c.decodeIfPresent(Bool.self, forKey: .enabled) ?? false
        bind = try c.decodeIfPresent(String.self, forKey: .bind) ?? "0.0.0.0"
        port = try c.decodeIfPresent(Int.self, forKey: .port) ?? 8080
        allowedCidrs = try c.decodeIfPresent([String].self, forKey: .allowedCidrs) ?? []
        interface = try c.decodeIfPresent(String.self, forKey: .interface) ?? "utun7"
        listenPort = try c.decodeIfPresent(Int.self, forKey: .listenPort) ?? 51820
        serverAddress = try c.decodeIfPresent(String.self, forKey: .serverAddress) ?? "10.77.0.1/24"
        endpoint = try c.decodeIfPresent(String.self, forKey: .endpoint)
        effectiveEndpoint = try c.decodeIfPresent(String.self, forKey: .effectiveEndpoint)
        ddnsDomain = try c.decodeIfPresent(String.self, forKey: .ddnsDomain)
        presharedKey = try c.decodeIfPresent(Bool.self, forKey: .presharedKey) ?? true
        wireguardAdminEnabled = try c.decodeIfPresent(Bool.self, forKey: .wireguardAdminEnabled) ?? false
        helperInstalled = try c.decodeIfPresent(Bool.self, forKey: .helperInstalled) ?? false
        helperError = try c.decodeIfPresent(String.self, forKey: .helperError)
        tunnelRunning = try c.decodeIfPresent(Bool.self, forKey: .tunnelRunning) ?? false
        tunnelStatus = try c.decodeIfPresent(String.self, forKey: .tunnelStatus)
        configPath = try c.decodeIfPresent(String.self, forKey: .configPath)
    }

    enum CodingKeys: String, CodingKey {
        case enabled, bind, port, allowedCidrs, interface, listenPort, serverAddress
        case endpoint, effectiveEndpoint, ddnsDomain, presharedKey, wireguardAdminEnabled
        case helperInstalled, helperError, tunnelRunning, tunnelStatus, configPath
    }
}

public struct WireguardConfigUpdate: Encodable, Sendable, Equatable {
    public var enabled: Bool
    public var bind: String
    public var port: Int
    public var allowedCidrs: [String]
    public var interface: String
    public var listenPort: Int
    public var serverAddress: String
    public var endpoint: String?
    public var presharedKey: Bool
    public var wireguardAdminEnabled: Bool

    public init(
        enabled: Bool,
        bind: String,
        port: Int,
        allowedCidrs: [String],
        interface: String,
        listenPort: Int,
        serverAddress: String,
        endpoint: String?,
        presharedKey: Bool,
        wireguardAdminEnabled: Bool
    ) {
        self.enabled = enabled
        self.bind = bind
        self.port = port
        self.allowedCidrs = allowedCidrs
        self.interface = interface
        self.listenPort = listenPort
        self.serverAddress = serverAddress
        self.endpoint = endpoint
        self.presharedKey = presharedKey
        self.wireguardAdminEnabled = wireguardAdminEnabled
    }

    enum CodingKeys: String, CodingKey {
        case enabled, bind, port, allowedCidrs, interface, listenPort, serverAddress
        case endpoint, presharedKey, wireguardAdminEnabled
    }
}
