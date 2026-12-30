import Foundation
import Testing
@testable import FreesideCore

@Test func ddnsConfigEditKeepsOrClearsToken() throws {
    let root: [String: Any] = [
        "ddns": [
            "enabled": true,
            "updateUrl": "https://dns.example/update?token={token}",
            "domain": "old.example",
            "ipCheckUrl": "https://ip.example/ip",
            "intervalSeconds": 300,
            "token": "existing-secret",
        ],
        "models": [["name": "A", "id": "owner/A"]],
    ]
    let keep = ConfigFileEditor.applyingDdns(
        to: root,
        update: DdnsConfigUpdate(
            enabled: false,
            updateUrl: "https://dns.example/update?token={token}",
            domain: "new.example",
            ipCheckUrl: "https://ip.example/ip",
            intervalSeconds: 120,
            token: nil,
            clearToken: false
        )
    )
    let ddns = try #require(keep["ddns"] as? [String: Any])
    #expect(ddns["enabled"] as? Bool == false)
    #expect(ddns["domain"] as? String == "new.example")
    #expect(ddns["intervalSeconds"] as? Double == 120)
    #expect(ddns["token"] as? String == "existing-secret")

    let replace = ConfigFileEditor.applyingDdns(
        to: keep,
        update: DdnsConfigUpdate(
            enabled: true,
            updateUrl: "https://dns.example/update?token={token}",
            domain: "new.example",
            ipCheckUrl: "https://ip.example/ip",
            intervalSeconds: 120,
            token: "new-secret",
            clearToken: false
        )
    )
    #expect((replace["ddns"] as? [String: Any])?["token"] as? String == "new-secret")

    let cleared = ConfigFileEditor.applyingDdns(
        to: replace,
        update: DdnsConfigUpdate(
            enabled: false,
            updateUrl: "https://dns.example/update?token={token}",
            domain: "new.example",
            ipCheckUrl: "https://ip.example/ip",
            intervalSeconds: 120,
            token: nil,
            clearToken: true
        )
    )
    let clearedDdns = try #require(cleared["ddns"] as? [String: Any])
    #expect(clearedDdns["token"] == nil)
    #expect((cleared["models"] as? [[String: Any]])?.count == 1)
}
