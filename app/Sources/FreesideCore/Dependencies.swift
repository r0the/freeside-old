import Foundation

/// Runtime dependency status of the server (`GET /status` -> `dependencies`,
/// and `GET /v1/proxy/deps` -> the same shape).
///
/// Splash is a hard runtime dependency: Freeside supervises exactly one
/// Splash instance. The version matters because the server's output
/// adapter parses Splash's human-readable output, and that parsing is
/// version-dependent.
public struct DependencyStatus: Decodable, Sendable, Equatable {
    public struct Splash: Decodable, Sendable, Equatable {
        /// The Splash version in use, if one was found.
        public var version: String?
        /// Where it came from: `bundled`, `system` or `configured`.
        public var source: String?
        /// Whether the server's output adapter understands this version.
        public var supported: Bool
        /// A warning about the installation, if any.
        public var warning: String?

        enum CodingKeys: String, CodingKey {
            case version, source, supported, warning
        }

        public init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: CodingKeys.self)
            version = try c.decodeIfPresent(String.self, forKey: .version)
            source = try c.decodeIfPresent(String.self, forKey: .source)
            supported = try c.decodeIfPresent(Bool.self, forKey: .supported) ?? false
            warning = try c.decodeIfPresent(String.self, forKey: .warning)
        }
    }

    public struct Model: Decodable, Sendable, Equatable {
        /// The model's id in the Splash model store.
        public var id: String
        /// The model's name.
        public var name: String
        /// Size of the weights in bytes, if known.
        public var sizeBytes: Int64?
        /// Whether the weights are present locally.
        public var available: Bool

        enum CodingKeys: String, CodingKey {
            case id, name, sizeBytes, available
        }

        public init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: CodingKeys.self)
            id = try c.decodeIfPresent(String.self, forKey: .id) ?? ""
            name = try c.decodeIfPresent(String.self, forKey: .name) ?? ""
            sizeBytes = try c.decodeIfPresent(Int64.self, forKey: .sizeBytes)
            available = try c.decodeIfPresent(Bool.self, forKey: .available) ?? false
        }
    }

    public var splash: Splash?
    public var models: [Model]

    enum CodingKeys: String, CodingKey {
        case splash, models
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        splash = try? c.decodeIfPresent(Splash.self, forKey: .splash)
        models = (try? c.decodeIfPresent([Model].self, forKey: .models)) ?? []
    }
}

extension DependencyStatus {
    /// The number of models whose weights are present locally.
    public var availableModelCount: Int {
        models.filter(\.available).count
    }

    /// The total size of the model weights in bytes.
    public var totalSizeBytes: Int64 {
        models.compactMap(\.sizeBytes).reduce(0, +)
    }
}

/// Formats a byte count the way the server and the status page do.
public func formatByteCount(_ bytes: Int64) -> String {
    let units = ["B", "KB", "MB", "GB", "TB"]
    var value = Double(bytes)
    var unit = 0
    while value >= 1024 && unit + 1 < units.count {
        value /= 1024
        unit += 1
    }
    if unit == 0 {
        return "\(bytes) \(units[unit])"
    }
    return String(format: "%.1f %@", value, units[unit])
}
