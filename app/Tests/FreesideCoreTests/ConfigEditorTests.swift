import Foundation
import Testing
@testable import FreesideCore

@Test func wireguardConfigEditPreservesOtherSectionsAndClearsEndpoint() throws {
    let root: [String: Any] = [
        "listen": ["host": "127.0.0.1", "port": 8000],
        "wireguard": [
            "enabled": false,
            "endpoint": "old.example.com:51820",
            "peers": [["name": "legacy"]],
        ],
        "models": [["name": "A", "id": "owner/A"]],
    ]
    let update = WireguardConfigUpdate(
        enabled: true,
        bind: "0.0.0.0",
        port: 8080,
        allowedCidrs: ["10.77.0.0/24"],
        interface: "utun8",
        listenPort: 51821,
        serverAddress: "10.77.0.1/24",
        endpoint: nil,
        presharedKey: false,
        wireguardAdminEnabled: false
    )
    let updated = ConfigFileEditor.applyingWireguard(to: root, update: update)
    let wg = try #require(updated["wireguard"] as? [String: Any])
    #expect(wg["enabled"] as? Bool == true)
    #expect(wg["bind"] as? String == "0.0.0.0")
    #expect(wg["port"] as? Int == 8080)
    #expect(wg["listenPort"] as? Int == 51821)
    #expect(wg["presharedKey"] as? Bool == false)
    #expect(wg["endpoint"] == nil)
    #expect((wg["peers"] as? [[String: Any]])?.first?["name"] as? String == "legacy")
    #expect((updated["wireguardAdmin"] as? [String: Any])?["enabled"] as? Bool == false)
    #expect((updated["models"] as? [[String: Any]])?.count == 1)
    #expect((updated["listen"] as? [String: Any])?["port"] as? Int == 8000)

    let withEndpoint = ConfigFileEditor.applyingWireguard(
        to: updated,
        update: WireguardConfigUpdate(
            enabled: true,
            bind: "0.0.0.0",
            port: 8080,
            allowedCidrs: ["10.77.0.0/24"],
            interface: "utun8",
            listenPort: 51821,
            serverAddress: "10.77.0.1/24",
            endpoint: " new.example.com ",
            presharedKey: true,
            wireguardAdminEnabled: true
        )
    )
    let endpoint = (withEndpoint["wireguard"] as? [String: Any])?["endpoint"] as? String
    #expect(endpoint == "new.example.com")
    let data = try ConfigFileEditor.serialize(withEndpoint)
    #expect(data.last == 0x0A)
    let reparsed = try JSONSerialization.jsonObject(with: data) as? [String: Any]
    #expect(reparsed?["wireguard"] != nil)
}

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
