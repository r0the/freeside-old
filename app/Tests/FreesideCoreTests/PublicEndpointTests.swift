import Testing
@testable import FreesideCore

@Test func formatsIPv4PublicEndpoint() {
    #expect(PublicEndpoint.hostPort(ip: "203.0.113.10", port: 51820) == "203.0.113.10:51820")
}

@Test func bracketsIPv6PublicEndpoint() {
    #expect(PublicEndpoint.hostPort(ip: "2001:db8::1", port: 51820) == "[2001:db8::1]:51820")
    #expect(PublicEndpoint.hostPort(ip: " 2001:db8::1 ", port: 51820) == "[2001:db8::1]:51820")
}
