import Foundation

/// The installed `freeside` binary the app manages. Resolution order:
/// `FREESIDE_BINARY` env, the app bundle's Resources, `freeside` on PATH,
/// then a Cargo build next to the working directory (for `swift run`).
public struct FreesideBinary: Sendable {
    public var url: URL

    public init(url: URL) { self.url = url }

    public static func resolve() -> FreesideBinary? {
        var candidates: [URL] = []
        if let env = ProcessInfo.processInfo.environment["FREESIDE_BINARY"], !env.isEmpty {
            candidates.append(URL(fileURLWithPath: env))
        }
        if let bundled = Bundle.main.url(forResource: "freeside", withExtension: nil, subdirectory: nil) {
            candidates.append(bundled)
        }
        if let path = ProcessInfo.processInfo.environment["PATH"] {
            for dir in path.split(separator: ":") {
                candidates.append(URL(fileURLWithPath: String(dir)).appendingPathComponent("freeside"))
            }
        }
        let cwd = URL(fileURLWithPath: FileManager.default.currentDirectoryPath)
        for relative in ["../target/release/freeside", "../target/debug/freeside",
                         "target/release/freeside", "target/debug/freeside"] {
            candidates.append(cwd.appendingPathComponent(relative).standardizedFileURL)
        }
        return candidates.compactMap { FreesideBinary(url: $0) }.first { $0.url.isExecutableFile }
    }

    public static func resolve(candidates: [URL]) -> FreesideBinary? {
        candidates.first { $0.isExecutableFile }.map { FreesideBinary(url: $0) }
    }
}

private extension URL {
    var isExecutableFile: Bool {
        var isDir: ObjCBool = false
        return FileManager.default.fileExists(atPath: path, isDirectory: &isDir)
            && !isDir.boolValue
            && FileManager.default.isExecutableFile(atPath: path)
    }
}

/// The Splash payload archive shipped with the app bundle or next to the
/// server binary (`splash-payload.tar.gz`). The app installs it before
/// registering the LaunchAgent so a clean install needs no archive download.
public enum BundledPayload {
    public static func resolve(binary: FreesideBinary? = nil, bundle: Bundle = .main) -> URL? {
        var candidates: [URL] = []
        if let url = bundle.url(forResource: "splash-payload", withExtension: "tar.gz") {
            candidates.append(url)
        }
        if let url = bundle.url(forResource: "splash-payload", withExtension: "tgz") {
            candidates.append(url)
        }
        if let binary, !binary.url.path.isEmpty {
            let dir = binary.url.deletingLastPathComponent()
            candidates.append(dir.appendingPathComponent("splash-payload.tar.gz"))
            candidates.append(
                dir.deletingLastPathComponent().appendingPathComponent("Resources/splash-payload.tar.gz"))
        }
        return candidates.first { FileManager.default.fileExists(atPath: $0.path) }
    }
}

public struct DoctorCheck: Decodable, Sendable {
    public var name: String
    public var ok: Bool
    public var detail: String

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        name = try c.decodeIfPresent(String.self, forKey: .name) ?? ""
        ok = try c.decodeIfPresent(Bool.self, forKey: .ok) ?? false
        detail = try c.decodeIfPresent(String.self, forKey: .detail) ?? ""
    }

    enum CodingKeys: String, CodingKey { case name, ok, detail }
}

public struct ListenInfo: Decodable, Sendable {
    public var host: String?
    public var port: Int?

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        host = try c.decodeIfPresent(String.self, forKey: .host)
        port = try c.decodeIfPresent(Int.self, forKey: .port)
    }

    enum CodingKeys: String, CodingKey { case host, port }
}

public struct DoctorReport: Decodable, Sendable {
    public var status: String
    public var version: String
    public var configPath: String
    public var listen: ListenInfo?
    public var checks: [DoctorCheck]
    public var problems: [String]
    public var dependencies: DependencyStatus?

    public var hasProblems: Bool { !problems.isEmpty }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        status = try c.decodeIfPresent(String.self, forKey: .status) ?? ""
        version = try c.decodeIfPresent(String.self, forKey: .version) ?? ""
        configPath = try c.decodeIfPresent(String.self, forKey: .configPath) ?? ""
        listen = try c.decodeIfPresent(ListenInfo.self, forKey: .listen)
        checks = try c.decodeIfPresent([DoctorCheck].self, forKey: .checks) ?? []
        problems = try c.decodeIfPresent([String].self, forKey: .problems) ?? []
        dependencies = try? c.decodeIfPresent(DependencyStatus.self, forKey: .dependencies)
    }

    enum CodingKeys: String, CodingKey {
        case status, version, configPath, listen, checks, problems, dependencies
    }
}

public struct ServiceStatus: Sendable, Equatable {
    public var loaded: Bool
    public var pid: Int?
    public var plistPath: String
    public var plistExists: Bool

    public static func parse(_ stdout: String) -> ServiceStatus {
        var loaded = false
        var pid: Int? = nil
        var plistPath = ""
        var plistExists = false
        var sawExistsLine = false
        for line in stdout.split(separator: "\n") {
            let trimmed = line.trimmingCharacters(in: .whitespaces)
            if trimmed.hasPrefix("Plist:") {
                plistPath = trimmed.dropFirst("Plist:".count).trimmingCharacters(in: .whitespaces)
            } else if trimmed.hasPrefix("Plist exists:") {
                sawExistsLine = true
                plistExists = trimmed.contains("yes")
            } else if trimmed.hasPrefix("Loaded:") {
                loaded = trimmed.contains("yes")
                if let range = trimmed.range(of: "(pid ", options: [.backwards]),
                   let end = trimmed[range.upperBound...].firstIndex(of: ")") {
                    pid = Int(trimmed[range.upperBound..<end])
                }
            }
        }
        // Older output has no "Plist exists" line; a loaded agent implies one.
        if !sawExistsLine && loaded { plistExists = true }
        return ServiceStatus(loaded: loaded, pid: pid, plistPath: plistPath, plistExists: plistExists)
    }
}

public enum ConfigInstaller {
    /// Copies `template` to `destination` when the destination does not
    /// exist yet. Returns whether a file was created.
    public static func ensureConfig(template: URL, destination: URL) throws -> Bool {
        guard !FileManager.default.fileExists(atPath: destination.path) else { return false }
        try FileManager.default.createDirectory(
            at: destination.deletingLastPathComponent(), withIntermediateDirectories: true)
        try FileManager.default.copyItem(at: template, to: destination)
        try FileManager.default.setAttributes(
            [.posixPermissions: 0o600], ofItemAtPath: destination.path)
        return true
    }
}

/// Compares the app's bundled server version with the installed server copy
/// so the app can replace an outdated or missing installation automatically.
public enum LocalServerVersion {
    public static func needsUpdate(appVersion: String?, installedVersion: String?) -> Bool {
        guard let appVersion = normalized(appVersion) else { return false }
        guard let installedVersion = normalized(installedVersion) else { return true }
        return installedVersion != appVersion
    }

    private static func normalized(_ version: String?) -> String? {
        let trimmed = version?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        guard !trimmed.isEmpty else { return nil }
        if trimmed.hasPrefix("v") || trimmed.hasPrefix("V") {
            return String(trimmed.dropFirst())
        }
        return trimmed
    }
}

public actor LocalService {
    private let binary: FreesideBinary
    private let installURL: URL
    private let configURL: URL
    private let payloadURL: URL?

    public init(
        binary: FreesideBinary,
        installURL: URL? = nil,
        configURL: URL? = nil,
        payloadURL: URL? = nil
    ) {
        self.binary = binary
        self.installURL = installURL ?? FileManager.default
            .urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
            .appendingPathComponent("Freeside/freeside")
        self.configURL = configURL ?? FileManager.default
            .urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
            .appendingPathComponent("Freeside/config.json")
        self.payloadURL = payloadURL ?? BundledPayload.resolve(binary: binary)
    }

    public func version() async throws -> String {
        let result = try await run(binary.url, arguments: ["--version"])
        guard result.exitCode == 0 else {
            throw FreesideError.unreachable("`freeside --version` schlug fehl")
        }
        return Self.parseVersion(result.stdout)
    }

    /// Version of the installed server copy, or `nil` when it is missing or
    /// cannot report a version.
    public func installedVersion() async throws -> String? {
        guard FileManager.default.isExecutableFile(atPath: installURL.path) else {
            return nil
        }
        let result = try await run(installURL, arguments: ["--version"])
        guard result.exitCode == 0 else { return nil }
        let version = Self.parseVersion(result.stdout)
        return version.isEmpty ? nil : version
    }

    private static func parseVersion(_ stdout: String) -> String {
        // Output looks like "freeside 0.2.0".
        let trimmed = stdout.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.split(separator: " ").last.map(String.init) ?? trimmed
    }

    /// Copies the app-bundled binary to the install location and writes
    /// the LaunchAgent plist with that copy. Idempotent when `force`.
    public func install(force: Bool = false) async throws -> String {
        if binary.url.standardizedFileURL != installURL.standardizedFileURL {
            try FileManager.default.createDirectory(
                at: installURL.deletingLastPathComponent(), withIntermediateDirectories: true)
            if FileManager.default.fileExists(atPath: installURL.path) {
                try FileManager.default.removeItem(at: installURL)
            }
            try FileManager.default.copyItem(at: binary.url, to: installURL)
            try FileManager.default.setAttributes(
                [.posixPermissions: 0o755], ofItemAtPath: installURL.path)
        }
        var output: [String] = []
        if let payloadURL {
            let payloadResult = try await run(
                installURL,
                arguments: ["--config", configURL.path, "deps", "update"],
                environment: ["FREESIDE_SPLASH_PAYLOAD": payloadURL.path],
                timeout: 180
            )
            if payloadResult.exitCode != 0 {
                let text = payloadResult.stderr.isEmpty ? payloadResult.stdout : payloadResult.stderr
                // Reinstalling the same app version keeps the existing payload.
                if !text.contains("already installed") {
                    throw FreesideError.unreachable(text)
                }
            } else if !payloadResult.stdout.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                output.append(payloadResult.stdout.trimmingCharacters(in: .whitespacesAndNewlines))
            }
        } else {
            output.append("Hinweis: Kein Splash-Payload im App-Bundle gefunden.")
        }
        var args = ["--config", configURL.path, "service", "install"]
        if force { args.append("--force") }
        let result = try await run(installURL, arguments: args)
        guard result.exitCode == 0 else {
            throw FreesideError.unreachable(result.stderr.isEmpty ? result.stdout : result.stderr)
        }
        output.append(result.stdout.trimmingCharacters(in: .whitespacesAndNewlines))
        return output.filter { !$0.isEmpty }.joined(separator: "\n")
    }

    public func start() async throws -> String {
        try await validateConfig()
        return try await action("start")
    }
    public func stop() async throws -> String { try await action("stop") }
    public func restart() async throws -> String {
        try await validateConfig()
        return try await action("restart")
    }
    public func uninstall() async throws -> String { try await action("uninstall") }

    /// Saves host-level DDNS settings directly to config.json, then asks the
    /// running server to reload via SIGHUP. The token stays in the file and
    /// never passes through a command line.
    public func saveDdnsConfig(_ update: DdnsConfigUpdate) async throws -> String {
        _ = try await mutateConfig { root in
            ConfigFileEditor.applyingDdns(to: root, update: update)
        }
        let reload = try await run(
            binary.url, arguments: ["--config", configURL.path, "config", "reload"], timeout: 30)
        guard reload.exitCode == 0 else {
            throw FreesideError.configuration(Self.cliMessage(reload))
        }
        return reload.stdout.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    /// Validates config.json with the CLI.
    public func validateConfig() async throws {
        let result = try await run(
            binary.url, arguments: ["--config", configURL.path, "config", "validate"], timeout: 30)
        guard result.exitCode == 0 else {
            throw FreesideError.configuration(Self.cliMessage(result))
        }
    }

    private func mutateConfig(
        _ mutate: ([String: Any]) -> [String: Any]
    ) async throws -> String {
        let fd = try await ConfigFileLock.acquireExclusive(at: configURL)
        defer { ConfigFileLock.release(fd) }
        let root = try ConfigFileEditor.readObject(at: configURL)
        let updated = mutate(root)
        let data = try ConfigFileEditor.serialize(updated)
        let temp = try ConfigFileEditor.writeTemporaryFile(data, nextTo: configURL)
        do {
            let result = try await run(
                binary.url,
                arguments: ["--config", temp.path, "config", "validate"],
                timeout: 30
            )
            guard result.exitCode == 0 else {
                throw FreesideError.configuration(Self.cliMessage(result))
            }
            try ConfigFileEditor.replace(configURL, with: temp)
        } catch {
            try? FileManager.default.removeItem(at: temp)
            throw error
        }
        return "Konfiguration gespeichert."
    }

    private static func cliMessage(
        _ result: ProcessResult,
        fallback: String = "Konfiguration konnte nicht geprüft werden."
    ) -> String {
        let raw = result.stderr.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            ? result.stdout : result.stderr
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.hasPrefix("Error: ") {
            return String(trimmed.dropFirst("Error: ".count))
        }
        return trimmed.isEmpty ? fallback : trimmed
    }

    public func status() async throws -> ServiceStatus {
        let result = try await run(binary.url, arguments: ["--config", configURL.path, "service", "status"])
        guard result.exitCode == 0 else {
            throw FreesideError.unreachable(result.stderr.isEmpty ? result.stdout : result.stderr)
        }
        return ServiceStatus.parse(result.stdout)
    }

    /// `doctor` exits non-zero when checks fail, but still prints the
    /// JSON report on stdout – parse it either way.
    public func doctor() async throws -> DoctorReport {
        let result = try await run(binary.url, arguments: [
            "--config", configURL.path, "doctor", "--format", "json",
        ])
        do {
            return try JSONDecoder().decode(DoctorReport.self, from: Data(result.stdout.utf8))
        } catch {
            if result.exitCode != 0 {
                throw FreesideError.unreachable(result.stderr.isEmpty ? "doctor fehlgeschlagen" : result.stderr)
            }
            throw FreesideError.decoding(error.localizedDescription)
        }
    }

    private func action(_ name: String) async throws -> String {
        let result = try await run(binary.url, arguments: ["--config", configURL.path, "service", name])
        guard result.exitCode == 0 else {
            throw FreesideError.unreachable(
                Self.cliMessage(result, fallback: "\(name) fehlgeschlagen."))
        }
        return result.stdout
    }

    private struct ProcessResult {
        var exitCode: Int32
        var stdout: String
        var stderr: String
    }

    private func run(
        _ executable: URL,
        arguments: [String],
        environment: [String: String] = [:],
        stdin: Data? = nil,
        timeout: TimeInterval = 15
    ) async throws -> ProcessResult {
        try await withCheckedThrowingContinuation { continuation in
            let process = Process()
            process.executableURL = executable
            process.arguments = arguments
            if !environment.isEmpty {
                var merged = ProcessInfo.processInfo.environment
                for (key, value) in environment { merged[key] = value }
                process.environment = merged
            }
            let stdoutPipe = Pipe()
            let stderrPipe = Pipe()
            process.standardOutput = stdoutPipe
            process.standardError = stderrPipe
            let stdinPipe: Pipe?
            if stdin != nil {
                let pipe = Pipe()
                process.standardInput = pipe
                stdinPipe = pipe
            } else {
                process.standardInput = FileHandle.nullDevice
                stdinPipe = nil
            }
            // A hung helper process must not wedge the UI (buttons stay
            // enabled via isBusy only while an action actually runs).
            let timer = DispatchSource.makeTimerSource(queue: .global())
            timer.schedule(deadline: .now() + timeout)
            timer.setEventHandler { [weak process] in
                process?.terminate()
            }
            timer.resume()
            process.terminationHandler = { process in
                timer.cancel()
                let stdout = String(
                    decoding: stdoutPipe.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self)
                let stderr = String(
                    decoding: stderrPipe.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self)
                continuation.resume(returning: ProcessResult(
                    exitCode: process.terminationStatus, stdout: stdout, stderr: stderr))
            }
            do {
                try process.run()
                if let stdin, let pipe = stdinPipe {
                    let handle = pipe.fileHandleForWriting
                    try handle.write(contentsOf: stdin)
                    try handle.close()
                }
            } catch {
                timer.cancel()
                continuation.resume(throwing: FreesideError.unreachable(error.localizedDescription))
            }
        }
    }
}
