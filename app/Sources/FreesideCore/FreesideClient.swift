import Foundation

/// Thin async HTTP client for the freeside server. Read-only endpoints are
/// plain GETs; control writes set the required `X-Freeside-Action` header.
public actor FreesideClient {
    private let session: URLSession

    public init(session: URLSession = .shared) {
        let config = session.configuration
        config.timeoutIntervalForRequest = 5
        config.timeoutIntervalForResource = 10
        self.session = URLSession(configuration: config)
    }

    public func health(for profile: ServerProfile) async throws -> HealthResponse {
        try await request(profile, path: "/health", type: HealthResponse.self)
    }

    public func status(for profile: ServerProfile, range: String? = nil) async throws -> ServerStatus {
        var path = "/status?format=json"
        if let range, !range.isEmpty {
            path += "&range=\(range.addingPercentEncoding(withAllowedCharacters: .urlQueryAllowed) ?? range)"
        }
        return try await request(profile, path: path, type: ServerStatus.self)
    }

    public func splashLog(
        for profile: ServerProfile, after: Int64, limit: Int = 5000
    ) async throws -> SplashLogPage {
        try await request(
            profile,
            path: "/v1/proxy/log?after=\(after)&limit=\(limit)",
            type: SplashLogPage.self
        )
    }

    public func ddns(for profile: ServerProfile) async throws -> DdnsInfo {
        try await request(profile, path: "/v1/proxy/ddns", type: DdnsInfo.self)
    }

    /// The server's runtime dependencies: Splash version and local models.
    public func dependencies(for profile: ServerProfile) async throws -> DependencyStatus {
        try await request(profile, path: "/v1/proxy/deps", type: DependencyStatus.self)
    }

    public func updateDdns(
        for profile: ServerProfile, update: DdnsConfigUpdate
    ) async throws -> DdnsInfo {
        let data = try JSONEncoder().encode(update)
        return try await request(
            profile,
            path: "/v1/proxy/ddns",
            method: "POST",
            body: data,
            headers: ["X-Freeside-Action": "ddns-config"],
            type: DdnsInfo.self
        )
    }

    public func ddnsCheck(for profile: ServerProfile) async throws -> DdnsInfo {
        try await request(
            profile,
            path: "/v1/proxy/ddns/check",
            method: "POST",
            body: Data("{}".utf8),
            headers: ["X-Freeside-Action": "ddns-check"],
            type: DdnsInfo.self
        )
    }

    public func ddnsUpdate(for profile: ServerProfile, force: Bool = false) async throws -> DdnsInfo {
        let body = try JSONEncoder().encode(["force": force])
        return try await request(
            profile,
            path: "/v1/proxy/ddns/update",
            method: "POST",
            body: body,
            headers: ["X-Freeside-Action": "ddns-update"],
            type: DdnsInfo.self
        )
    }

    // MARK: - WireGuard server configuration (local listener only)

    public func wireguardConfig(for profile: ServerProfile) async throws -> WireguardServerConfig {
        try await request(
            profile, path: "/v1/proxy/wireguard/config", type: WireguardServerConfig.self
        )
    }

    public func updateWireguardConfig(
        for profile: ServerProfile, update: WireguardConfigUpdate
    ) async throws -> WireguardServerConfig {
        let body = try JSONEncoder().encode(update)
        return try await request(
            profile,
            path: "/v1/proxy/wireguard/config",
            method: "POST",
            body: body,
            headers: ["X-Freeside-Action": "wireguard-config"],
            type: WireguardServerConfig.self
        )
    }

    // MARK: - WireGuard peers

    public func wireguardPeers(for profile: ServerProfile) async throws -> [WireguardPeer] {
        let list = try await request(
            profile, path: "/v1/proxy/wireguard/peers", type: WireguardPeerList.self
        )
        return list.peers
    }

    public func createWireguardPeer(
        for profile: ServerProfile,
        request create: WireguardPeerCreateRequest
    ) async throws -> WireguardEnrollment {
        let body = try JSONEncoder().encode(create)
        return try await request(
            profile,
            path: "/v1/proxy/wireguard/peers",
            method: "POST",
            body: body,
            headers: ["X-Freeside-Action": "wireguard-peer-create"],
            type: WireguardEnrollment.self
        )
    }

    public func rotateWireguardPeer(
        for profile: ServerProfile, name: String
    ) async throws -> WireguardEnrollment {
        let encoded = Self.pathComponent(name)
        return try await request(
            profile,
            path: "/v1/proxy/wireguard/peers/\(encoded)/rotate",
            method: "POST",
            body: nil,
            headers: ["X-Freeside-Action": "wireguard-peer-rotate"],
            type: WireguardEnrollment.self
        )
    }

    public func deleteWireguardPeer(
        for profile: ServerProfile, name: String
    ) async throws -> WireguardDeleteResponse {
        let encoded = Self.pathComponent(name)
        return try await request(
            profile,
            path: "/v1/proxy/wireguard/peers/\(encoded)",
            method: "DELETE",
            body: nil,
            headers: ["X-Freeside-Action": "wireguard-peer-delete"],
            type: WireguardDeleteResponse.self
        )
    }

    /// Returns the peer's profile as a QR-code PNG (contains the private key).
    public func wireguardPeerQR(
        for profile: ServerProfile, name: String
    ) async throws -> Data {
        let encoded = Self.pathComponent(name)
        return try await send(
            profile,
            path: "/v1/proxy/wireguard/peers/\(encoded)/qr",
            method: "POST",
            body: nil,
            headers: ["X-Freeside-Action": "wireguard-peer-qr"]
        )
    }

    private static func pathComponent(_ value: String) -> String {
        value.addingPercentEncoding(withAllowedCharacters: .urlPathAllowed) ?? value
    }

    private func request<T: Decodable>(
        _ profile: ServerProfile, path: String, type: T.Type
    ) async throws -> T {
        try await request(profile, path: path, method: "GET", body: nil, headers: [:], type: type)
    }

    private func request<T: Decodable>(
        _ profile: ServerProfile,
        path: String,
        method: String,
        body: Data?,
        headers: [String: String],
        type: T.Type
    ) async throws -> T {
        let data = try await send(
            profile, path: path, method: method, body: body, headers: headers)
        do {
            return try JSONDecoder().decode(type, from: data)
        } catch {
            throw FreesideError.decoding(error.localizedDescription)
        }
    }

    private func send(
        _ profile: ServerProfile,
        path: String,
        method: String,
        body: Data?,
        headers: [String: String]
    ) async throws -> Data {
        guard let base = profile.normalizedBaseURL,
              let url = URL(string: base + path)
        else { throw FreesideError.invalidURL(profile.baseURL) }

        var request = URLRequest(url: url)
        request.httpMethod = method
        if let body {
            request.httpBody = body
            request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        }
        for (name, value) in headers {
            request.setValue(value, forHTTPHeaderField: name)
        }

        let (data, response): (Data, URLResponse)
        do {
            (data, response) = try await session.data(for: request)
        } catch {
            throw FreesideError.unreachable(error.localizedDescription)
        }
        guard let http = response as? HTTPURLResponse else {
            throw FreesideError.unreachable("keine HTTP-Antwort")
        }
        guard (200..<300).contains(http.statusCode) else {
            if let message = Self.apiErrorMessage(from: data) {
                throw FreesideError.api(status: http.statusCode, message: message)
            }
            throw FreesideError.httpStatus(http.statusCode)
        }
        return data
    }

    private struct ApiErrorEnvelope: Decodable {
        struct Inner: Decodable {
            var message: String?
        }
        var error: Inner?
    }

    private static func apiErrorMessage(from data: Data) -> String? {
        guard let envelope = try? JSONDecoder().decode(ApiErrorEnvelope.self, from: data),
              let message = envelope.error?.message,
              !message.isEmpty
        else { return nil }
        return message
    }
}
