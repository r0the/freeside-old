import SwiftUI

/// Remote sidebar destination. It deliberately reuses the same model-catalog
/// view as the local sidebar; only the underlying profile differs.
struct RemoteModelsTabView: View {
    var body: some View {
        ModelsView(kind: .remote)
    }
}
