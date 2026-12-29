import FreesideCore
import SwiftUI

/// Read-only model overview for the currently selected remote provider.
/// Status polling supplies the configured models; dependencies supplies the
/// model-store inventory. Both are kept out of the activity view.
struct RemoteModelsTabView: View {
    @EnvironmentObject private var viewModel: AppViewModel

    var body: some View {
        ScrollView {
            GlassEffectContainer(spacing: 16) {
                VStack(alignment: .leading, spacing: 16) {
                    if let error = viewModel.errorMessage, !error.isEmpty {
                        Label(error, systemImage: "exclamationmark.triangle.fill")
                            .foregroundStyle(.orange)
                            .textSelection(.enabled)
                            .padding(10)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .glassEffect(.regular, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    }

                    if let status = viewModel.status {
                        ModelsPanel(models: status.proxy.models)
                    } else {
                        GlassPanel(title: "Modelle") {
                            Text(
                                viewModel.errorMessage == nil
                                    ? "Modelle werden geladen …"
                                    : "Keine Statusdaten verfügbar."
                            )
                            .font(.callout)
                            .foregroundStyle(.secondary)
                        }
                    }

                    if let deps = viewModel.dependencies {
                        DependencyModelsPanel(deps: deps)
                    } else if viewModel.errorMessage == nil {
                        GlassPanel(title: "Model-Store") {
                            Text("Model-Store wird geladen …")
                                .font(.callout)
                                .foregroundStyle(.secondary)
                        }
                    }
                }
                .frame(maxWidth: 900, alignment: .leading)
            }
            .padding()
        }
        .task(id: viewModel.selectedProfileID) {
            await viewModel.loadDependencies()
        }
    }
}
