import Foundation

/// Formats the server's public IP as a WireGuard `host:port` endpoint.
public enum PublicEndpoint {
    public static func hostPort(ip: String, port: Int) -> String {
        let trimmed = ip.trimmingCharacters(in: .whitespacesAndNewlines)
        let host: String
        if trimmed.contains(":"), !trimmed.hasPrefix("[") {
            host = "[\(trimmed)]"
        } else {
            host = trimmed
        }
        return "\(host):\(port)"
    }
}
