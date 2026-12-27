import Foundation
import Testing
@testable import FreesideCore

@Test func decodesWireguardPeerList() throws {
    let json = """
    {
      "endpoint": "freeside.example.com:51820",
      "peers": [
        {
          "name": "iphone",
          "publicKey": "cHVibGljLWtleQ==",
          "allowedIps": ["10.77.0.2/32"],
          "presharedKeySet": true,
          "createdAt": "2026-12-27T10:00:00Z",
          "note": "Beispielgerät",
          "hasStoredPrivateKey": true
        },
        {
          "name": "ipad",
          "publicKey": "cHVibGljLWtleTI=",
          "allowedIps": ["10.77.0.3/32"],
          "presharedKeySet": false,
          "createdAt": "2026-12-27T10:05:00Z",
          "hasStoredPrivateKey": true
        }
      ]
    }
    """.data(using: .utf8)!
    let list = try JSONDecoder().decode(WireguardPeerList.self, from: json)
    #expect(list.endpoint == "freeside.example.com:51820")
    #expect(list.peers.count == 2)
    #expect(list.peers[0].name == "iphone")
    #expect(list.peers[0].address == "10.77.0.2/32")
    #expect(list.peers[0].presharedKeySet == true)
    #expect(list.peers[0].note == "Beispielgerät")
    #expect(list.peers[1].presharedKeySet == false)
    #expect(list.peers[1].note == nil)
}

@Test func decodesWireguardEnrollmentWithQRPayload() throws {
    let json = """
    {
      "peer": {
        "name": "iphone",
        "publicKey": "cHVibGljLWtleQ==",
        "allowedIps": ["10.77.0.2/32"],
        "presharedKeySet": true,
        "createdAt": "2026-12-27T10:00:00Z",
        "hasStoredPrivateKey": true
      },
      "profile": {"format": "freeside-tunnel", "version": 1},
      "conf": "[Interface]\\nPrivateKey = c2VjcmV0\\n"
    }
    """.data(using: .utf8)!
    let enrollment = try JSONDecoder().decode(WireguardEnrollment.self, from: json)
    #expect(enrollment.peer.name == "iphone")
    #expect(enrollment.peer.allowedIps == ["10.77.0.2/32"])
    #expect(enrollment.conf.contains("[Interface]"))
}

@Test func encodesWireguardPeerCreateRequest() throws {
    let request = WireguardPeerCreateRequest(
        name: "iphone", note: "Beispielgerät", presharedKey: true)
    let data = try JSONEncoder().encode(request)
    let object = try #require(JSONSerialization.jsonObject(with: data) as? [String: Any])
    #expect(object["name"] as? String == "iphone")
    #expect(object["note"] as? String == "Beispielgerät")
    #expect(object["presharedKey"] as? Bool == true)

    let minimal = try JSONEncoder().encode(WireguardPeerCreateRequest(name: "ipad"))
    let minimalObject = try #require(JSONSerialization.jsonObject(with: minimal) as? [String: Any])
    #expect(minimalObject["name"] as? String == "ipad")
    #expect(minimalObject["note"] == nil)
    #expect(minimalObject["presharedKey"] == nil)
}

@Test func decodesWireguardStatusRuntimePeer() throws {
    let json = """
    {
      "status": "ok",
      "available": true,
      "running": true,
      "interface": "utun7",
      "peers": [
        {
          "name": "iphone",
          "publicKey": "cHVibGljLWtleQ==",
          "allowedIps": ["10.77.0.2/32"],
          "presharedKeySet": true,
          "hasStoredPrivateKey": true,
          "runtime": {
            "interface": "utun7",
            "endpoint": "203.0.113.9:51820",
            "allowedIps": ["10.77.0.2/32"],
            "presharedKeySet": true,
            "latestHandshake": 1700000100,
            "latestHandshakeAt": "2023-11-14T22:15:00Z",
            "transferRx": 4096,
            "transferTx": 8192,
            "persistentKeepalive": 25
          }
        }
      ]
    }
    """.data(using: .utf8)!
    let list = try JSONDecoder().decode(WireguardPeerList.self, from: json)
    let runtime = try #require(list.peers.first?.runtime)
    #expect(runtime.endpoint == "203.0.113.9:51820")
    #expect(runtime.latestHandshake == 1_700_000_100)
    #expect(runtime.transferRx == 4096)
    #expect(runtime.transferTx == 8192)
    #expect(runtime.persistentKeepalive == 25)
}

@Test func decodesWireguardServerConfigAndEncodesUpdate() throws {
    let json = """
    {
      "enabled": true,
      "bind": "0.0.0.0",
      "port": 8080,
      "allowedCidrs": ["10.77.0.0/24"],
      "interface": "utun7",
      "listenPort": 51820,
      "serverAddress": "10.77.0.1/24",
      "endpoint": null,
      "effectiveEndpoint": "example.com:51820",
      "ddnsDomain": "example.com",
      "presharedKey": true,
      "wireguardAdminEnabled": true,
      "helperInstalled": true,
      "helperError": "wg setconf failed: Address already in use",
      "tunnelRunning": true,
      "tunnelStatus": "ok"
    }
    """.data(using: .utf8)!
    let config = try JSONDecoder().decode(WireguardServerConfig.self, from: json)
    #expect(config.enabled)
    #expect(config.allowedCidrs == ["10.77.0.0/24"])
    #expect(config.effectiveEndpoint == "example.com:51820")
    #expect(config.helperInstalled)
    #expect(config.helperError?.contains("Address already in use") == true)
    #expect(config.tunnelRunning)

    let update = WireguardConfigUpdate(
        enabled: true, bind: "0.0.0.0", port: 8080, allowedCidrs: ["10.77.0.0/24"],
        interface: "utun7", listenPort: 51820, serverAddress: "10.77.0.1/24",
        endpoint: nil, presharedKey: true, wireguardAdminEnabled: true)
    let encoded = try JSONEncoder().encode(update)
    let object = try #require(JSONSerialization.jsonObject(with: encoded) as? [String: Any])
    #expect(object["listenPort"] as? Int == 51820)
    #expect(object["endpoint"] == nil || object["endpoint"] is NSNull)
}
