import Foundation
import Testing
@testable import FreesideCore

@Test func detectsLocalServerOwnedByAnotherUser() {
    let processList = """
    72384 alice       /Users/alice/repos/freeside/app/build/Freeside.app/Contents/MacOS/Freeside
    72410 alice       /Users/alice/Library/Application Support/Freeside/freeside
    74286 bob           /Users/alice/repos/freeside/app/build/Freeside.app/Contents/MacOS/Freeside
    """
    let candidates = LocalServerDetector.foreignExecutableCandidates(
        in: processList, currentUser: "bob")
    #expect(candidates.count == 1)
    let candidate = candidates[0]
    #expect(candidate.pid == 72410)
    #expect(candidate.user == "alice")
    #expect(candidate.executablePath == "/Users/alice/Library/Application Support/Freeside/freeside")

    let server = LocalServerDetector.parseServerArguments(
        "/Users/alice/Library/Application Support/Freeside/freeside --config /Users/alice/Library/Application Support/Freeside/config.json serve",
        candidate: candidate
    )
    #expect(server?.pid == 72410)
    #expect(server?.user == "alice")
    #expect(server?.configPath == "/Users/alice/Library/Application Support/Freeside/config.json")
}

@Test func ignoresOwnAndNonServeFreesideProcesses() {
    let processList = """
    100 alice       /Users/alice/Library/Application Support/Freeside/freeside
    200 bob           /Applications/Freeside.app/Contents/Resources/freeside
    """
    let candidates = LocalServerDetector.foreignExecutableCandidates(
        in: processList, currentUser: "bob")
    #expect(candidates.count == 1)
    #expect(candidates[0].pid == 100)

    let doctor = LocalServerDetector.parseServerArguments(
        "/Users/alice/Library/Application Support/Freeside/freeside doctor",
        candidate: candidates[0]
    )
    #expect(doctor == nil)
}

@Test func detectsConfigEqualsArgument() {
    let candidate = LocalServerDetector.ExecutableCandidate(
        pid: 50, user: "service", executablePath: "/opt/freeside/bin/freeside")
    let server = LocalServerDetector.parseServerArguments(
        "/opt/freeside/bin/freeside --config=/etc/freeside.json serve",
        candidate: candidate
    )
    #expect(server?.configPath == "/etc/freeside.json")
}

@Test func parsesServiceStatusLoaded() {
    let status = ServiceStatus.parse(
        "Configuration: /Users/x/Library/Application Support/Freeside/config.json\n" +
        "Plist:         /Users/x/Library/LaunchAgents/dev.freeside.plist\n" +
        "Plist exists:  yes\n" +
        "Loaded:        yes (pid 4242)\nStatus:        running\n")
    #expect(status.loaded == true)
    #expect(status.pid == 4242)
    #expect(status.plistPath == "/Users/x/Library/LaunchAgents/dev.freeside.plist")
    #expect(status.plistExists == true)
}

@Test func parsesServiceStatusNotLoaded() {
    let status = ServiceStatus.parse(
        "Plist:         /Users/x/Library/LaunchAgents/dev.freeside.plist\n" +
        "Plist exists:  no\n" +
        "Loaded:        no\nStatus:        not running\n")
    #expect(status.loaded == false)
    #expect(status.pid == nil)
    #expect(status.plistExists == false)
}

@Test func parsesLegacyStatusWithoutExistsLine() {
    let status = ServiceStatus.parse("Loaded:        yes (pid 99)\nStatus:        running\n")
    #expect(status.plistExists == true)
    let unloaded = ServiceStatus.parse("Loaded:        no\nStatus:        not running\n")
    #expect(unloaded.plistExists == false)
}

@Test func resolvesFirstExecutableCandidate() throws {
    let dir = FileManager.default.temporaryDirectory
        .appendingPathComponent("freeside-bin-\(UUID().uuidString)")
    try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
    defer { try? FileManager.default.removeItem(at: dir) }
    let missing = dir.appendingPathComponent("missing")
    let real = dir.appendingPathComponent("freeside")
    try Data().write(to: real)
    try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: real.path)
    #expect(FreesideBinary.resolve(candidates: [missing, real])?.url == real)
    #expect(FreesideBinary.resolve(candidates: [missing]) == nil)
}

@Test func ensuresConfigWithoutOverwriting() throws {
    let dir = FileManager.default.temporaryDirectory
        .appendingPathComponent("freeside-config-\(UUID().uuidString)")
    let template = dir.appendingPathComponent("template.json")
    let destination = dir.appendingPathComponent("nested/config.json")
    try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
    try Data("{\"splash\":{}}".utf8).write(to: template)
    defer { try? FileManager.default.removeItem(at: dir) }

    #expect(try ConfigInstaller.ensureConfig(template: template, destination: destination) == true)
    #expect(try String(contentsOf: destination, encoding: .utf8) == "{\"splash\":{}}")
    let attributes = try FileManager.default.attributesOfItem(atPath: destination.path)
    let permissions = attributes[.posixPermissions] as? NSNumber
    #expect(permissions?.intValue == 0o600)

    try Data("{\"changed\":true}".utf8).write(to: destination)
    #expect(try ConfigInstaller.ensureConfig(template: template, destination: destination) == false)
    #expect(try String(contentsOf: destination, encoding: .utf8) == "{\"changed\":true}")
}

@Test func decodesDoctorReport() throws {
    let json = """
    {"status":"problems","version":"0.2.0","configPath":"/tmp/config.json",
     "listen":{"host":"127.0.0.1","port":8000},
     "checks":[{"name":"splash-binary","ok":false,"detail":"not found"},
               {"name":"local-port","ok":true,"detail":"Port 8000: free"}],
     "problems":["not found"],
     "dependencies":{"splash":{"version":"1.9.2","source":"bundled","supported":true},
                     "models":[]}}
    """.data(using: .utf8)!
    let report = try JSONDecoder().decode(DoctorReport.self, from: json)
    #expect(report.hasProblems == true)
    #expect(report.listen?.port == 8000)
    #expect(report.checks.count == 2)
    #expect(report.checks[1].ok == true)
    #expect(report.dependencies?.splash?.version == "1.9.2")
    #expect(report.dependencies?.splash?.supported == true)
}

@Test func decodesDoctorReportWithoutDependencies() throws {
    let json = """
    {"status":"ok","version":"0.2.0","configPath":"/tmp/config.json",
     "checks":[],"problems":[]}
    """.data(using: .utf8)!
    let report = try JSONDecoder().decode(DoctorReport.self, from: json)
    #expect(report.dependencies == nil)
    #expect(report.checks.isEmpty)
}

@Test func detectsWhenInstalledServerVersionDiffersFromApp() {
    #expect(LocalServerVersion.needsUpdate(appVersion: "0.3.2", installedVersion: "0.3.1"))
    #expect(LocalServerVersion.needsUpdate(appVersion: "0.3.2", installedVersion: nil))
    #expect(!LocalServerVersion.needsUpdate(appVersion: "0.3.2", installedVersion: "0.3.2"))
    #expect(!LocalServerVersion.needsUpdate(appVersion: "v0.3.2", installedVersion: "0.3.2"))
    #expect(!LocalServerVersion.needsUpdate(appVersion: nil, installedVersion: "0.3.1"))
}

@Test func readsVersionOfInstalledServerBinary() async throws {
    let dir = FileManager.default.temporaryDirectory
        .appendingPathComponent("freeside-installed-\(UUID().uuidString)")
    try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
    defer { try? FileManager.default.removeItem(at: dir) }
    let binary = dir.appendingPathComponent("bundled-freeside")
    try Data().write(to: binary)
    let installed = dir.appendingPathComponent("installed-freeside")
    try Data("#!/bin/sh\necho 'freeside 0.3.1'\n".utf8).write(to: installed)
    try FileManager.default.setAttributes(
        [.posixPermissions: 0o755], ofItemAtPath: installed.path)
    let service = LocalService(
        binary: FreesideBinary(url: binary),
        installURL: installed,
        configURL: dir.appendingPathComponent("config.json")
    )
    #expect(try await service.installedVersion() == "0.3.1")

    let missing = LocalService(
        binary: FreesideBinary(url: binary),
        installURL: dir.appendingPathComponent("missing"),
        configURL: dir.appendingPathComponent("config.json")
    )
    #expect(try await missing.installedVersion() == nil)
}

@Test func detectsWhenWireguardHelperNeedsInstall() throws {
    let dir = FileManager.default.temporaryDirectory
        .appendingPathComponent("freeside-helper-\(UUID().uuidString)")
    try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
    defer { try? FileManager.default.removeItem(at: dir) }

    func writeExecutable(_ url: URL, _ content: String) throws {
        try FileManager.default.createDirectory(
            at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        try Data(content.utf8).write(to: url)
        try FileManager.default.setAttributes(
            [.posixPermissions: 0o755], ofItemAtPath: url.path)
    }

    let binary = dir.appendingPathComponent("bundle/freeside")
    let bundledTools = dir.appendingPathComponent("bundle/tools")
    let helper = dir.appendingPathComponent("system/helper")
    let plist = dir.appendingPathComponent("system/helper.plist")
    let installedTools = dir.appendingPathComponent("system/tools")
    try writeExecutable(binary, "server-v2")
    try writeExecutable(bundledTools.appendingPathComponent("wireguard-go"), "wg-go-v2")
    try writeExecutable(bundledTools.appendingPathComponent("wg"), "wg-v2")

    func needsInstall() -> Bool {
        WireguardHelperInstallation.needsInstall(
            binaryPath: binary,
            bundledTools: bundledTools,
            helperBinary: helper,
            helperPlist: plist,
            toolsDirectory: installedTools
        )
    }

    #expect(needsInstall())
    try writeExecutable(helper, "server-v2")
    try Data().write(to: plist)
    try writeExecutable(installedTools.appendingPathComponent("wireguard-go"), "wg-go-v2")
    try writeExecutable(installedTools.appendingPathComponent("wg"), "wg-v2")
    #expect(!needsInstall())

    try writeExecutable(helper, "server-v1")
    #expect(needsInstall())
    try writeExecutable(helper, "server-v2")
    try writeExecutable(installedTools.appendingPathComponent("wg"), "wg-v1")
    #expect(needsInstall())
    try writeExecutable(installedTools.appendingPathComponent("wg"), "wg-v2")
    try FileManager.default.removeItem(at: plist)
    #expect(needsInstall())
}

@Test func resolvesBundledSplashPayloadNextToBinary() throws {
    let dir = FileManager.default.temporaryDirectory
        .appendingPathComponent("freeside-payload-\(UUID().uuidString)")
    try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
    defer { try? FileManager.default.removeItem(at: dir) }
    let payload = dir.appendingPathComponent("splash-payload.tar.gz")
    try Data("payload".utf8).write(to: payload)
    let binary = FreesideBinary(url: dir.appendingPathComponent("freeside"))
    let resolved = BundledPayload.resolve(binary: binary, bundle: Bundle(path: dir.path) ?? .main)
    #expect(resolved?.standardizedFileURL == payload.standardizedFileURL)
}

@Test func helperOperationsUseTrustedHelperBinary() async throws {
    let dir = FileManager.default.temporaryDirectory
        .appendingPathComponent("freeside-helper-binary-\(UUID().uuidString)")
    try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
    defer { try? FileManager.default.removeItem(at: dir) }

    let untrusted = dir.appendingPathComponent("untrusted-freeside")
    let trusted = dir.appendingPathComponent("trusted-freeside")
    let untrustedScript = """
    #!/bin/sh
    echo 'untrusted binary called' >&2
    exit 97
    """
    let trustedScript = """
    #!/bin/sh
    cat >/dev/null
    printf '%s\\n' '{"running":true,"mode":"client","clientId":"test-client"}'
    """
    try Data(untrustedScript.utf8).write(to: untrusted)
    try Data(trustedScript.utf8).write(to: trusted)
    for executable in [untrusted, trusted] {
        try FileManager.default.setAttributes(
            [.posixPermissions: 0o755], ofItemAtPath: executable.path)
    }

    let service = LocalService(
        binary: FreesideBinary(url: untrusted),
        helperBinary: FreesideBinary(url: trusted),
        installURL: dir.appendingPathComponent("installed-freeside"),
        configURL: dir.appendingPathComponent("config.json")
    )
    #expect(service.helperBinary?.url == trusted)

    _ = try await service.installWireguardHelper()
    _ = try await service.uninstallWireguardHelper()
    let status = try await service.helperTunnelStatus()
    #expect(status.running)
    #expect(status.mode == "client")
    _ = try await service.helperStopServerTunnel()

    let request = WireguardClientTunnelRequest(
        id: "test-client",
        address: "10.0.0.2/32",
        mtu: 1420,
        privateKey: "private",
        publicKey: "public",
        presharedKey: nil,
        endpoint: "example.com:51820",
        allowedIps: ["10.0.0.0/24"],
        keepalive: 25
    )
    _ = try await service.applyClientTunnel(request)
    let id = UUID()
    _ = try await service.stopClientTunnel(id: id)
    _ = try await service.clientTunnelStatus(id: id)
}
