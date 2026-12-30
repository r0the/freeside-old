import Foundation

/// The server-managed model catalog (`models.json`).
public struct ModelCatalog: Decodable, Sendable {
    public var defaultModel: String?
    public var models: [CatalogModel]
    public var removed: [RemovedCatalogModel]

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        defaultModel = try c.decodeIfPresent(String.self, forKey: .defaultModel)
        models = try c.decodeIfPresent([CatalogModel].self, forKey: .models) ?? []
        removed = try c.decodeIfPresent([RemovedCatalogModel].self, forKey: .removed) ?? []
    }

    enum CodingKeys: String, CodingKey {
        case defaultModel, models, removed
    }
}

/// One active catalog entry. `key` is the stable identifier that survives
/// renames and is emitted as `modelKey` in logs and stats.
public struct CatalogModel: Decodable, Identifiable, Sendable {
    public var key: String
    public var slot: Int?
    /// Upstream Hugging Face model id (encoded as `id` by the server).
    public var modelID: String
    public var name: String
    public var aliases: [String]
    public var args: [String]
    public var env: [String: String]
    public var generationDefaults: GenerationDefaults?
    public var lora: LoraReference?
    public var created: Double?
    public var isDefault: Bool
    public var availability: Availability?

    public var id: String { key }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        key = try c.decodeIfPresent(String.self, forKey: .key) ?? ""
        slot = try c.decodeIfPresent(Int.self, forKey: .slot)
        modelID = try c.decodeIfPresent(String.self, forKey: .modelID) ?? ""
        name = try c.decodeIfPresent(String.self, forKey: .name) ?? modelID
        aliases = try c.decodeIfPresent([String].self, forKey: .aliases) ?? []
        args = try c.decodeIfPresent([String].self, forKey: .args) ?? []
        env = try c.decodeIfPresent([String: String].self, forKey: .env) ?? [:]
        generationDefaults = try c.decodeIfPresent(GenerationDefaults.self, forKey: .generationDefaults)
        lora = try c.decodeIfPresent(LoraReference.self, forKey: .lora)
        created = try c.decodeIfPresent(Double.self, forKey: .created)
        isDefault = try c.decodeIfPresent(Bool.self, forKey: .isDefault) ?? false
        availability = try c.decodeIfPresent(Availability.self, forKey: .availability)
    }

    enum CodingKeys: String, CodingKey {
        case key, slot, name, aliases, args, env, generationDefaults, lora, created, availability
        case modelID = "id"
        case isDefault = "default"
    }
}

/// A removed catalog entry (tombstone). Its key is never reused and its
/// weights can be deleted explicitly after confirmation.
public struct RemovedCatalogModel: Decodable, Identifiable, Hashable, Sendable {
    public var key: String
    public var slot: Int?
    public var modelID: String
    public var name: String
    public var deletedAt: String?

    public var id: String { key }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        key = try c.decodeIfPresent(String.self, forKey: .key) ?? ""
        slot = try c.decodeIfPresent(Int.self, forKey: .slot)
        modelID = try c.decodeIfPresent(String.self, forKey: .modelID) ?? ""
        name = try c.decodeIfPresent(String.self, forKey: .name) ?? modelID
        deletedAt = try c.decodeIfPresent(String.self, forKey: .deletedAt)
    }

    enum CodingKeys: String, CodingKey {
        case key, slot, name, deletedAt
        case modelID = "id"
    }
}

public struct GenerationDefaults: Codable, Sendable {
    public var temperature: Double?
    public var topP: Double?
    public var topK: Int?

    public init(temperature: Double? = nil, topP: Double? = nil, topK: Int? = nil) {
        self.temperature = temperature
        self.topP = topP
        self.topK = topK
    }
}

public struct LoraReference: Codable, Sendable {
    public var id: String
    public var revision: String?
    public var path: String?

    public init(id: String, revision: String? = nil, path: String? = nil) {
        self.id = id
        self.revision = revision
        self.path = path
    }
}

public struct ModelAddRequest: Encodable, Sendable {
    public var id: String
    public var name: String?
    public var aliases: [String]
    public var generationDefaults: GenerationDefaults?
    public var lora: LoraReference?
    public var makeDefault: Bool

    public init(
        id: String,
        name: String? = nil,
        aliases: [String] = [],
        generationDefaults: GenerationDefaults? = nil,
        lora: LoraReference? = nil,
        makeDefault: Bool = false
    ) {
        self.id = id
        self.name = name
        self.aliases = aliases
        self.generationDefaults = generationDefaults
        self.lora = lora
        self.makeDefault = makeDefault
    }

    enum CodingKeys: String, CodingKey {
        case id, name, aliases, generationDefaults, lora
        case makeDefault = "default"
    }
}

public struct ModelRenameRequest: Encodable, Sendable {
    public var name: String
    public var aliases: [String]

    public init(name: String, aliases: [String]) {
        self.name = name
        self.aliases = aliases
    }
}

public struct ModelRemoveRequest: Encodable, Sendable {
    public var newDefault: String?

    public init(newDefault: String? = nil) {
        self.newDefault = newDefault
    }
}

public struct ModelWeightsDeletion: Decodable, Sendable {
    public var key: String?
    public var id: String?
    public var name: String?
    public var bytesFreed: Int64?
    public var pinOwnersRemoved: Int?
    public var pinsRemoved: Int?
    public var snapshotsRemoved: Int?
    public var blobsRemoved: Int?
    public var resolvedRemoved: Bool?

    enum CodingKeys: String, CodingKey {
        case key, id, name, bytesFreed
        case pinOwnersRemoved, pinsRemoved, snapshotsRemoved, blobsRemoved, resolvedRemoved
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        key = try c.decodeIfPresent(String.self, forKey: .key)
        id = try c.decodeIfPresent(String.self, forKey: .id)
        name = try c.decodeIfPresent(String.self, forKey: .name)
        bytesFreed = try c.decodeIfPresent(Int64.self, forKey: .bytesFreed)
        pinOwnersRemoved = try c.decodeIfPresent(Int.self, forKey: .pinOwnersRemoved)
        pinsRemoved = try c.decodeIfPresent(Int.self, forKey: .pinsRemoved)
        snapshotsRemoved = try c.decodeIfPresent(Int.self, forKey: .snapshotsRemoved)
        blobsRemoved = try c.decodeIfPresent(Int.self, forKey: .blobsRemoved)
        resolvedRemoved = try c.decodeIfPresent(Bool.self, forKey: .resolvedRemoved)
    }
}

public struct ModelDownloadResponse: Decodable, Sendable {
    public var object: String?
    public var model: String?
    public var status: String?
    public var availability: Availability?
}

public struct ModelSwitchResponse: Decodable, Sendable {
    public var object: String?
    public var model: String?
    public var upstreamModel: String?
    public var previousModel: String?
    public var phase: String?
}

public struct ModelPreset: Decodable, Identifiable, Sendable {
    public var id: String
    public var name: String
    public var aliases: [String]
    public var description: String

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        name = try c.decode(String.self, forKey: .name)
        aliases = try c.decodeIfPresent([String].self, forKey: .aliases) ?? []
        description = try c.decodeIfPresent(String.self, forKey: .description) ?? ""
    }

    enum CodingKeys: String, CodingKey { case id, name, aliases, description }
}

public struct ModelLoraResponse: Decodable, Sendable {
    public var object: String?
    public var key: String?
    public var id: String?
    public var available: Bool?
}

public struct ModelPresetsResponse: Decodable, Sendable {
    public var models: [ModelPreset]

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        models = try c.decodeIfPresent([ModelPreset].self, forKey: .models) ?? []
    }

    enum CodingKeys: String, CodingKey { case models }
}
