import Foundation

/// Status of the server-side DynDNS client (`GET /status` -> `ddns`, and
/// `GET /v1/proxy/ddns` -> `status`).
public struct DdnsStatus: Decodable, Sendable, Equatable {
    public var enabled: Bool?
    public var intervalSeconds: Double?
    public var currentIp: String?
    public var lastReportedIp: String?
    public var lastCheckAt: String?
    public var lastUpdateAt: String?
    public var lastResult: String?
    public var lastHttpStatus: Int?
    public var lastError: String?

    enum CodingKeys: String, CodingKey {
        case enabled, intervalSeconds, currentIp, lastReportedIp
        case lastCheckAt, lastUpdateAt, lastResult, lastHttpStatus, lastError
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        enabled = try c.decodeIfPresent(Bool.self, forKey: .enabled)
        intervalSeconds = try c.decodeIfPresent(Double.self, forKey: .intervalSeconds)
        currentIp = try c.decodeIfPresent(String.self, forKey: .currentIp)
        lastReportedIp = try c.decodeIfPresent(String.self, forKey: .lastReportedIp)
        lastCheckAt = try c.decodeIfPresent(String.self, forKey: .lastCheckAt)
        lastUpdateAt = try c.decodeIfPresent(String.self, forKey: .lastUpdateAt)
        lastResult = try c.decodeIfPresent(String.self, forKey: .lastResult)
        lastHttpStatus = try c.decodeIfPresent(Int.self, forKey: .lastHttpStatus)
        lastError = try c.decodeIfPresent(String.self, forKey: .lastError)
    }
}

public struct DdnsInfo: Decodable, Sendable, Equatable {
    public var enabled: Bool
    public var updateUrl: String
    public var domain: String
    public var ipCheckUrl: String
    public var intervalSeconds: Double
    public var tokenSet: Bool
    public var tokenSource: String?
    public var stateFile: String?
    public var status: DdnsStatus?

    enum CodingKeys: String, CodingKey {
        case enabled, updateUrl, domain, ipCheckUrl, intervalSeconds
        case tokenSet, tokenSource, stateFile, status
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        enabled = try c.decodeIfPresent(Bool.self, forKey: .enabled) ?? false
        updateUrl = try c.decodeIfPresent(String.self, forKey: .updateUrl) ?? ""
        domain = try c.decodeIfPresent(String.self, forKey: .domain) ?? ""
        ipCheckUrl = try c.decodeIfPresent(String.self, forKey: .ipCheckUrl) ?? ""
        intervalSeconds = try c.decodeIfPresent(Double.self, forKey: .intervalSeconds) ?? 300
        tokenSet = try c.decodeIfPresent(Bool.self, forKey: .tokenSet) ?? false
        tokenSource = try c.decodeIfPresent(String.self, forKey: .tokenSource)
        stateFile = try c.decodeIfPresent(String.self, forKey: .stateFile)
        status = try? c.decodeIfPresent(DdnsStatus.self, forKey: .status)
    }
}

public struct DdnsConfigUpdate: Encodable, Sendable, Equatable {
    public var enabled: Bool
    public var updateUrl: String
    public var domain: String
    public var ipCheckUrl: String
    public var intervalSeconds: Double
    public var token: String?
    public var clearToken: Bool

    public init(
        enabled: Bool,
        updateUrl: String,
        domain: String,
        ipCheckUrl: String,
        intervalSeconds: Double,
        token: String?,
        clearToken: Bool
    ) {
        self.enabled = enabled
        self.updateUrl = updateUrl
        self.domain = domain
        self.ipCheckUrl = ipCheckUrl
        self.intervalSeconds = intervalSeconds
        self.token = token
        self.clearToken = clearToken
    }

    enum CodingKeys: String, CodingKey {
        case enabled, updateUrl, domain, ipCheckUrl, intervalSeconds, token, clearToken
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(enabled, forKey: .enabled)
        try c.encode(updateUrl, forKey: .updateUrl)
        try c.encode(domain, forKey: .domain)
        try c.encode(ipCheckUrl, forKey: .ipCheckUrl)
        try c.encode(intervalSeconds, forKey: .intervalSeconds)
        try c.encodeIfPresent(token, forKey: .token)
        try c.encode(clearToken, forKey: .clearToken)
    }
}
