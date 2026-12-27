import Foundation
import Testing
@testable import FreesideCore

@Test func decodesDdnsInfoAndStatus() throws {
    let json = """
    {
      "enabled": true,
      "updateUrl": "https://dns.example/update?ip={ip}&domain={domain}&token={token}",
      "domain": "host.example",
      "ipCheckUrl": "https://ip.example/ip",
      "intervalSeconds": 60,
      "tokenSet": true,
      "tokenSource": "config",
      "stateFile": "/tmp/ddns.json",
      "status": {
        "enabled": true,
        "intervalSeconds": 60,
        "currentIp": "203.0.113.7",
        "lastReportedIp": "203.0.113.7",
        "lastResult": "updated",
        "lastHttpStatus": 200,
        "lastError": null
      }
    }
    """.data(using: .utf8)!
    let info = try JSONDecoder().decode(DdnsInfo.self, from: json)
    #expect(info.enabled == true)
    #expect(info.domain == "host.example")
    #expect(info.tokenSet == true)
    #expect(info.tokenSource == "config")
    #expect(info.status?.currentIp == "203.0.113.7")
    #expect(info.status?.lastResult == "updated")
    #expect(info.status?.lastHttpStatus == 200)
}

@Test func decodesStatusDdnsSectionTolerantly() throws {
    let json = """
    {
      "proxy": {"phase": "ready"},
      "ddns": {"enabled": false, "lastResult": "disabled"}
    }
    """.data(using: .utf8)!
    let status = try JSONDecoder().decode(ServerStatus.self, from: json)
    #expect(status.ddns?.enabled == false)
    #expect(status.ddns?.lastResult == "disabled")
}

@Test func encodesDdnsConfigUpdateWithoutEmptyToken() throws {
    let update = DdnsConfigUpdate(
        enabled: true,
        updateUrl: "https://dns.example/update?ip={ip}",
        domain: "host.example",
        ipCheckUrl: "https://ip.example",
        intervalSeconds: 120,
        token: nil,
        clearToken: false
    )
    let data = try JSONEncoder().encode(update)
    let object = try JSONSerialization.jsonObject(with: data) as? [String: Any]
    #expect(object?["enabled"] as? Bool == true)
    #expect(object?["intervalSeconds"] as? Double == 120)
    #expect(object?["token"] == nil)
    #expect(object?["clearToken"] as? Bool == false)

    let withToken = DdnsConfigUpdate(
        enabled: false,
        updateUrl: "https://dns.example/update",
        domain: "host.example",
        ipCheckUrl: "https://ip.example",
        intervalSeconds: 300,
        token: "secret",
        clearToken: false
    )
    let tokenData = try JSONEncoder().encode(withToken)
    let tokenObject = try JSONSerialization.jsonObject(with: tokenData) as? [String: Any]
    #expect(tokenObject?["token"] as? String == "secret")
}
