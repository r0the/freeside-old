import Foundation
import Testing
@testable import FreesideCore

@Test func decodesModelCatalogWithRemovedEntries() throws {
    let json = """
    {
      "object": "model.catalog",
      "defaultModel": "model-a-1a2b",
      "models": [
        {
          "key": "model-a-1a2b",
          "slot": 0,
          "id": "owner/Model-A",
          "name": "Model-A",
          "aliases": ["a", "A Alias"],
          "args": ["--lora", "~/loras/de"],
          "env": {"HF_HOME": "/tmp/hf"},
          "generationDefaults": {"temperature": 0.7, "topP": 0.9, "topK": 40},
          "lora": {"id": "owner/adapter", "path": "~/loras/de"},
          "created": 123,
          "default": true,
          "availability": {"state": "missing", "localAvailable": false}
        }
      ],
      "removed": [
        {
          "key": "model-b-9z8y",
          "slot": 1,
          "id": "owner/Model-B",
          "name": "Model-B",
          "deletedAt": "2026-12-28T12:00:00.000Z"
        }
      ]
    }
    """.data(using: .utf8)!
    let catalog = try JSONDecoder().decode(ModelCatalog.self, from: json)
    #expect(catalog.defaultModel == "model-a-1a2b")
    #expect(catalog.models.count == 1)
    let model = try #require(catalog.models.first)
    #expect(model.id == "model-a-1a2b")
    #expect(model.key == "model-a-1a2b")
    #expect(model.modelID == "owner/Model-A")
    #expect(model.name == "Model-A")
    #expect(model.aliases == ["a", "A Alias"])
    #expect(model.args == ["--lora", "~/loras/de"])
    #expect(model.env["HF_HOME"] == "/tmp/hf")
    #expect(model.generationDefaults?.temperature == 0.7)
    #expect(model.lora?.id == "owner/adapter")
    #expect(model.isDefault)
    #expect(model.availability?.state == "missing")
    #expect(catalog.removed.count == 1)
    #expect(catalog.removed[0].key == "model-b-9z8y")
    #expect(catalog.removed[0].modelID == "owner/Model-B")
}

@Test func encodesModelCatalogRequests() throws {
    let encoder = JSONEncoder()
    encoder.outputFormatting = [.sortedKeys]

    let add = ModelAddRequest(
        id: "owner/Model-C",
        name: "Model-C",
        aliases: ["c"],
        generationDefaults: GenerationDefaults(temperature: 0.7, topP: 0.9, topK: 40),
        lora: LoraReference(id: "owner/adapter", path: "~/loras/de"),
        makeDefault: true
    )
    let addObject = try JSONSerialization.jsonObject(with: encoder.encode(add)) as? [String: Any]
    #expect(addObject?["id"] as? String == "owner/Model-C")
    #expect(addObject?["name"] as? String == "Model-C")
    #expect(addObject?["aliases"] as? [String] == ["c"])
    #expect(addObject?["args"] == nil)
    #expect(addObject?["env"] == nil)
    let defaults = addObject?["generationDefaults"] as? [String: Any]
    #expect(defaults?["temperature"] as? Double == 0.7)
    #expect(defaults?["topP"] as? Double == 0.9)
    #expect(defaults?["topK"] as? Int == 40)
    let lora = addObject?["lora"] as? [String: Any]
    #expect(lora?["id"] as? String == "owner/adapter")
    #expect(addObject?["default"] as? Bool == true)

    let rename = ModelRenameRequest(name: "Neu", aliases: [])
    let renameObject = try JSONSerialization.jsonObject(with: encoder.encode(rename)) as? [String: Any]
    #expect(renameObject?["name"] as? String == "Neu")
    #expect(renameObject?["aliases"] as? [String] == [])

    let remove = ModelRemoveRequest(newDefault: "model-b-1")
    let removeObject = try JSONSerialization.jsonObject(with: encoder.encode(remove)) as? [String: Any]
    #expect(removeObject?["newDefault"] as? String == "model-b-1")
}

@Test func decodesWeightsDeletionSummary() throws {
    let json = """
    {
      "object": "model.weights.delete",
      "key": "model-b-9z8y",
      "id": "owner/Model-B",
      "name": "Model-B",
      "pinOwnersRemoved": 1,
      "pinsRemoved": 2,
      "snapshotsRemoved": 1,
      "blobsRemoved": 3,
      "bytesFreed": 4294967296,
      "resolvedRemoved": true
    }
    """.data(using: .utf8)!
    let deletion = try JSONDecoder().decode(ModelWeightsDeletion.self, from: json)
    #expect(deletion.key == "model-b-9z8y")
    #expect(deletion.bytesFreed == 4_294_967_296)
    #expect(deletion.resolvedRemoved == true)
}

@Test func statusModelDecodesModelKey() throws {
    let json = """
    {"name": "Model-A", "modelKey": "model-a-1a2b", "default": true}
    """.data(using: .utf8)!
    let model = try JSONDecoder().decode(StatusModel.self, from: json)
    #expect(model.modelKey == "model-a-1a2b")
    #expect(model.isDefault == true)
}

@Test func decodesModelDownloadResponse() throws {
    let json = """
    {"object": "proxy.download", "model": "Model-A",
     "availability": {"state": "downloading", "localAvailable": false}}
    """.data(using: .utf8)!
    let response = try JSONDecoder().decode(ModelDownloadResponse.self, from: json)
    #expect(response.model == "Model-A")
    #expect(response.availability?.state == "downloading")
}

@Test func decodesModelPresets() throws {
    let json = """
    {"object": "model.presets", "models": [
      {"id": "owner/model:Q4", "name": "Model Q4", "aliases": ["q4"], "description": "Test"}
    ]}
    """.data(using: .utf8)!
    let response = try JSONDecoder().decode(ModelPresetsResponse.self, from: json)
    #expect(response.models.count == 1)
    #expect(response.models[0].id == "owner/model:Q4")
    #expect(response.models[0].aliases == ["q4"])
}

@Test func decodesModelSwitchResponse() throws {
    let json = """
    {"object": "proxy.switch", "model": "Model-A", "upstreamModel": "owner/Model-A",
     "previousModel": "Model-B", "phase": "ready"}
    """.data(using: .utf8)!
    let response = try JSONDecoder().decode(ModelSwitchResponse.self, from: json)
    #expect(response.model == "Model-A")
    #expect(response.previousModel == "Model-B")
    #expect(response.phase == "ready")
}
