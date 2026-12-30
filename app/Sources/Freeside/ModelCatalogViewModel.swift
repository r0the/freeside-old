import FreesideCore

/// A value snapshot of the model-catalog state plus the operations needed by
/// the shared model-catalog UI. The containing view observes the concrete
/// local or app view model, so both server kinds can use the same SwiftUI view.
struct ModelCatalogViewModel {
    var catalog: ModelCatalog?
    var errorMessage: String?
    var message: String?
    var busy: Bool
    var isRunning: Bool
    var canManage: Bool
    var runningHint: String
    var managementHint: String

    var loadCatalog: (Bool) async -> Void
    var loadPresets: () async -> [ModelPreset]
    var clearFeedback: () -> Void
    var addModel: (ModelAddRequest) async -> Bool
    var renameModel: (String, String, [String]) async -> Bool
    var setDefaultModel: (String) async -> Bool
    var removeModel: (String, String?) async -> Bool
    var downloadModel: (String) async -> Bool
    var cancelModelDownload: (String) async -> Bool
    var switchModel: (String) async -> Bool
    var downloadLora: (String) async -> Bool
    var deleteModelWeights: (String) async -> Bool
}
