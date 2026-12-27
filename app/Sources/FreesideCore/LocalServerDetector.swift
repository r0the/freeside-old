import Darwin
import Foundation

/// A `freeside serve` process on this machine that belongs to another
/// macOS user. The app cannot manage that user's LaunchAgent, but it can
/// still show that the local server is running and who owns it.
public struct LocalServerProcess: Equatable, Sendable {
    public var pid: Int
    public var user: String
    public var binaryPath: String
    public var configPath: String?

    public init(pid: Int, user: String, binaryPath: String, configPath: String?) {
        self.pid = pid
        self.user = user
        self.binaryPath = binaryPath
        self.configPath = configPath
    }
}

public enum LocalServerDetector {
    private static let subcommands: Set<String> = [
        "serve", "doctor", "ddns", "deps", "wireguard", "service",
    ]

    public static func currentUserName() -> String {
        if let passwd = getpwuid(geteuid()), let name = passwd.pointee.pw_name {
            return String(cString: name)
        }
        return NSUserName()
    }

    public static func detectForeignServer(currentUser: String = currentUserName()) -> LocalServerProcess? {
        guard let executables = runPS(["-axww", "-o", "pid=,user=,comm="]) else { return nil }
        let candidates = foreignExecutableCandidates(in: executables, currentUser: currentUser)
        for candidate in candidates {
            guard let arguments = runPS(["-p", "\(candidate.pid)", "-ww", "-o", "args="]) else { continue }
            if let server = parseServerArguments(arguments, candidate: candidate) {
                return server
            }
        }
        return nil
    }

    struct ExecutableCandidate: Equatable, Sendable {
        var pid: Int
        var user: String
        var executablePath: String
    }

    static func foreignExecutableCandidates(
        in output: String, currentUser: String
    ) -> [ExecutableCandidate] {
        var candidates: [ExecutableCandidate] = []
        for line in output.split(whereSeparator: \.isNewline) {
            let trimmed = line.trimmingCharacters(in: .whitespaces)
            guard !trimmed.isEmpty else { continue }
            let parts = trimmed.split(maxSplits: 2, whereSeparator: { $0 == " " || $0 == "\t" })
            guard parts.count == 3, let pid = Int(parts[0]) else { continue }
            let user = String(parts[1])
            guard user != currentUser else { continue }
            let path = String(parts[2]).trimmingCharacters(in: .whitespaces)
            guard !path.isEmpty,
                  URL(fileURLWithPath: path).lastPathComponent == "freeside"
            else { continue }
            candidates.append(ExecutableCandidate(pid: pid, user: user, executablePath: path))
        }
        return candidates
    }

    static func parseServerArguments(
        _ arguments: String, candidate: ExecutableCandidate
    ) -> LocalServerProcess? {
        let tokens = arguments.split(whereSeparator: \.isWhitespace).map(String.init)
        guard tokens.contains("serve") else { return nil }
        var configPath: String?
        if let index = tokens.firstIndex(of: "--config"), index + 1 < tokens.count {
            // `ps` joins arguments with spaces and does not quote them, so a
            // config path containing spaces (the default lives under
            // "Application Support") spans multiple tokens. `serve` ends it
            // when the option precedes the subcommand.
            let remaining = tokens[(index + 1)...]
            let end = remaining.firstIndex(of: "serve")
                ?? remaining.firstIndex(where: { Self.subcommands.contains($0) })
                ?? remaining.endIndex
            let pathTokens = remaining[..<end]
            if !pathTokens.isEmpty {
                configPath = pathTokens.joined(separator: " ")
            }
        } else if let argIndex = tokens.firstIndex(where: { $0.hasPrefix("--config=") }) {
            let first = String(tokens[argIndex].dropFirst("--config=".count))
            let remaining = tokens[(argIndex + 1)...]
            let end = remaining.firstIndex(of: "serve")
                ?? remaining.firstIndex(where: { Self.subcommands.contains($0) })
                ?? remaining.endIndex
            configPath = ([first] + remaining[..<end]).joined(separator: " ")
        }
        return LocalServerProcess(
            pid: candidate.pid,
            user: candidate.user,
            binaryPath: candidate.executablePath,
            configPath: configPath
        )
    }

    private static func runPS(_ arguments: [String]) -> String? {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/bin/ps")
        process.arguments = arguments
        let pipe = Pipe()
        process.standardOutput = pipe
        process.standardError = FileHandle.nullDevice
        do {
            try process.run()
        } catch {
            return nil
        }
        let data = pipe.fileHandleForReading.readDataToEndOfFile()
        process.waitUntilExit()
        guard process.terminationStatus == 0 else { return nil }
        return String(data: data, encoding: .utf8)
    }
}
