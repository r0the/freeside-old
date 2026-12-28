import Darwin
import Foundation

/// Direct edits of the operator-owned `config.json`.
///
/// The app is the editor for host-level settings; the CLI only validates and
/// triggers a reload (SIGHUP). Writes are serialized with the same sibling
/// lock file as the Rust side (`.config.json.lock`), go to a `0600` temporary
/// file first, are validated by the CLI, and only then replace `config.json`
/// atomically.
enum ConfigFileEditor {
    static func readObject(at url: URL) throws -> [String: Any] {
        let data = try Data(contentsOf: url)
        guard let root = try JSONSerialization.jsonObject(with: data) as? [String: Any] else {
            throw FreesideError.configuration("config.json enthält kein JSON-Objekt.")
        }
        return root
    }

    static func applyingWireguard(
        to root: [String: Any],
        update: WireguardConfigUpdate
    ) -> [String: Any] {
        var result = root
        var wg = result["wireguard"] as? [String: Any] ?? [:]
        wg["enabled"] = update.enabled
        wg["bind"] = update.bind
        wg["port"] = update.port
        wg["allowedCidrs"] = update.allowedCidrs
        wg["interface"] = update.interface
        wg["listenPort"] = update.listenPort
        wg["serverAddress"] = update.serverAddress
        if let endpoint = update.endpoint?.trimmingCharacters(in: .whitespacesAndNewlines),
           !endpoint.isEmpty {
            wg["endpoint"] = endpoint
        } else {
            wg.removeValue(forKey: "endpoint")
        }
        wg["presharedKey"] = update.presharedKey
        result["wireguard"] = wg
        var admin = result["wireguardAdmin"] as? [String: Any] ?? [:]
        admin["enabled"] = update.wireguardAdminEnabled
        result["wireguardAdmin"] = admin
        return result
    }

    static func applyingDdns(
        to root: [String: Any],
        update: DdnsConfigUpdate
    ) -> [String: Any] {
        var result = root
        var ddns = result["ddns"] as? [String: Any] ?? [:]
        ddns["enabled"] = update.enabled
        ddns["updateUrl"] = update.updateUrl
        ddns["domain"] = update.domain
        ddns["ipCheckUrl"] = update.ipCheckUrl
        ddns["intervalSeconds"] = update.intervalSeconds
        if update.clearToken {
            ddns.removeValue(forKey: "token")
        } else if let token = update.token, !token.isEmpty {
            ddns["token"] = token
        }
        result["ddns"] = ddns
        return result
    }

    static func serialize(_ root: [String: Any]) throws -> Data {
        var data = try JSONSerialization.data(
            withJSONObject: root,
            options: [.prettyPrinted, .sortedKeys]
        )
        data.append(0x0A)
        return data
    }

    /// Writes a `0600` temporary file next to `url` and returns its URL.
    static func writeTemporaryFile(_ data: Data, nextTo url: URL) throws -> URL {
        let directory = url.deletingLastPathComponent()
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        let temp = directory.appendingPathComponent(
            ".\(url.lastPathComponent).\(UUID().uuidString).tmp")
        guard FileManager.default.createFile(
            atPath: temp.path,
            contents: nil,
            attributes: [.posixPermissions: 0o600]
        ) else {
            throw FreesideError.configuration("Temporäre Konfigurationsdatei konnte nicht angelegt werden.")
        }
        do {
            let handle = try FileHandle(forWritingTo: temp)
            try handle.write(contentsOf: data)
            try handle.synchronize()
            try handle.close()
        } catch {
            try? FileManager.default.removeItem(at: temp)
            throw error
        }
        return temp
    }

    /// Atomically replaces `url` with the already validated temporary file.
    static func replace(_ url: URL, with temp: URL) throws {
        let result = temp.path.withCString { source in
            url.path.withCString { destination in
                Darwin.rename(source, destination)
            }
        }
        guard result == 0 else {
            throw FreesideError.configuration(
                "Konfigurationsdatei konnte nicht ersetzt werden: \(String(cString: strerror(errno)))")
        }
    }
}

/// Advisory lock matching the Rust sibling lock file (`.<name>.lock`).
enum ConfigFileLock {
    static func acquireExclusive(at url: URL, timeout: TimeInterval = 5) async throws -> Int32 {
        let directory = url.deletingLastPathComponent()
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        let lockURL = directory.appendingPathComponent(".\(url.lastPathComponent).lock")
        let fd = lockURL.path.withCString { path in
            Darwin.open(path, O_CREAT | O_RDWR, 0o600)
        }
        guard fd >= 0 else {
            throw FreesideError.configuration(
                "Konfigurations-Lock konnte nicht geöffnet werden: \(String(cString: strerror(errno)))")
        }
        _ = fchmod(fd, 0o600)
        let deadline = Date().addingTimeInterval(timeout)
        while true {
            if flock(fd, LOCK_EX | LOCK_NB) == 0 {
                return fd
            }
            let code = errno
            if code != EWOULDBLOCK && code != EAGAIN {
                close(fd)
                throw FreesideError.configuration(
                    "Konfigurations-Lock fehlgeschlagen: \(String(cString: strerror(code)))")
            }
            if Date() >= deadline {
                close(fd)
                throw FreesideError.configuration(
                    "Zeitüberschreitung beim Warten auf den Konfigurations-Lock.")
            }
            try await Task.sleep(nanoseconds: 50_000_000)
        }
    }

    static func release(_ fd: Int32) {
        _ = flock(fd, LOCK_UN)
        _ = close(fd)
    }
}
