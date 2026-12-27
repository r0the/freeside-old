import Foundation
import Testing
@testable import FreesideCore

@Test func decodesDependenciesFromStatus() throws {
    let json = """
    {
      "proxy": {"phase": "ready"},
      "dependencies": {
        "splash": {"version": "1.9.2", "source": "bundled", "supported": true},
        "models": [
          {"id": "unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_XL",
           "name": "Qwen4-35B-A3B-GGUF:UD-Q4_K_XL",
           "sizeBytes": 37142186528, "available": true},
          {"id": "meta-models/Muse-Glimmer-1.5-30B-GGUF:INT4-Q4_K",
           "name": "Muse-Glimmer-1.5-30B-GGUF:INT4-Q4_K",
           "sizeBytes": 17350567200, "available": false}
        ]
      }
    }
    """.data(using: .utf8)!
    let status = try JSONDecoder().decode(ServerStatus.self, from: json)
    let deps = try #require(status.dependencies)
    #expect(deps.splash?.version == "1.9.2")
    #expect(deps.splash?.source == "bundled")
    #expect(deps.splash?.supported == true)
    #expect(deps.models.count == 2)
    #expect(deps.models[0].available == true)
    #expect(deps.models[0].sizeBytes == 37_142_186_528)
    #expect(deps.models[1].available == false)
    #expect(deps.availableModelCount == 1)
    #expect(deps.totalSizeBytes == 37_142_186_528 + 17_350_567_200)
}

@Test func decodesUnsupportedSplashWithWarning() throws {
    let json = """
    {
      "splash": {"version": "1.8.0", "source": "system", "supported": false,
                 "warning": "Splash 1.8.0 is not supported by the output adapter (requires Splash 1.9 or newer)"},
      "models": []
    }
    """.data(using: .utf8)!
    let deps = try JSONDecoder().decode(DependencyStatus.self, from: json)
    #expect(deps.splash?.supported == false)
    #expect(deps.splash?.warning?.contains("requires Splash 1.9 or newer") == true)
    #expect(deps.availableModelCount == 0)
    #expect(deps.totalSizeBytes == 0)
}

@Test func decodesDependenciesWithMissingSplash() throws {
    let json = #"{"models": []}"#.data(using: .utf8)!
    let deps = try JSONDecoder().decode(DependencyStatus.self, from: json)
    #expect(deps.splash == nil)
    #expect(deps.models.isEmpty)
}

@Test func dependenciesAreOptionalOnStatus() throws {
    let json = #"{"proxy": {"phase": "ready"}}"#.data(using: .utf8)!
    let status = try JSONDecoder().decode(ServerStatus.self, from: json)
    #expect(status.dependencies == nil)
}

@Test func formatsByteCounts() {
    #expect(formatByteCount(0) == "0 B")
    #expect(formatByteCount(512) == "512 B")
    #expect(formatByteCount(1024) == "1.0 KB")
    #expect(formatByteCount(37_142_186_528) == "34.6 GB")
}
