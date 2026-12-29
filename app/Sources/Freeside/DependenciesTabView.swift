import FreesideCore
import SwiftUI

/// Runtime dependencies of the server: the Splash version in use. The model
/// store inventory is shown separately in the remote models view.
///
/// Splash is a hard runtime dependency, and its version matters: the
/// server parses Splash's human-readable output, and that parsing is
/// version-dependent. A version the server does not understand is
/// reported here rather than silently mis-parsing the status output.
struct DependenciesTabView: View {
    @EnvironmentObject private var viewModel: AppViewModel

    private var deps: DependencyStatus? {
        viewModel.dependencies
    }

    var body: some View {
        ScrollView {
            GlassEffectContainer(spacing: 16) {
                VStack(alignment: .leading, spacing: 16) {
                    splashPanel
                }
                .frame(maxWidth: 900, alignment: .leading)
            }
            .padding()
        }
        .task(id: viewModel.selectedProfileID) {
            await viewModel.loadDependencies()
        }
    }

    // MARK: - Splash

    private var splashPanel: some View {
        let splash = deps?.splash
        return GlassPanel(title: "Splash") {
            HStack(spacing: 8) {
                StatusBadge(text: splashBadge(splash).0, tone: splashBadge(splash).1)
                if let version = splash?.version {
                    Text("Version \(version)")
                        .font(.callout)
                        .foregroundStyle(.secondary)
                }
                Spacer()
                if let source = splash?.source {
                    Text(sourceLabel(source))
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
            }
            if let warning = splash?.warning, !warning.isEmpty {
                Label(warning, systemImage: "exclamationmark.triangle.fill")
                    .foregroundStyle(.orange)
                    .textSelection(.enabled)
            }
            Text(
                "Splash wird als gebündeltes Paket installiert und gegen die Ausgabe-Adapter-Version des Servers geprüft."
            )
            .font(.caption)
            .foregroundStyle(.secondary)
        }
    }

    // MARK: - Helpers

    private func splashBadge(_ splash: DependencyStatus.Splash?) -> (String, BadgeTone) {
        guard let splash else { return ("–", .neutral) }
        if splash.version == nil { return ("Nicht gefunden", .err) }
        return splash.supported ? ("Unterstützt", .ok) : ("Nicht unterstützt", .err)
    }

    private func sourceLabel(_ source: String) -> String {
        switch source {
        case "bundled": return "gebündelt"
        case "system": return "System"
        case "configured": return "konfiguriert"
        default: return source
        }
    }
}

/// Model-store inventory for a remote provider. Kept separate from the
/// Splash dependency panel so activity views do not contain a model overview.
struct DependencyModelsPanel: View {
    let deps: DependencyStatus?

    var body: some View {
        let models = deps?.models ?? []
        return GlassPanel(title: "Model-Store", subtitle: "\(models.count) Modelle") {
            if models.isEmpty {
                Text("Keine Modelle im Model-Store gefunden.")
                    .font(.callout)
                    .foregroundStyle(.secondary)
            } else {
                LazyVGrid(
                    columns: [GridItem(.adaptive(minimum: 220), spacing: 8)],
                    alignment: .leading,
                    spacing: 8
                ) {
                    StatTile(label: "Modelle", value: "\(models.count)")
                    StatTile(label: "Verfügbar", value: "\(deps?.availableModelCount ?? 0)")
                    StatTile(label: "Größe", value: formatByteCount(deps?.totalSizeBytes ?? 0))
                }
                Divider()
                VStack(alignment: .leading, spacing: 8) {
                    ForEach(models, id: \.id) { model in
                        HStack(alignment: .firstTextBaseline, spacing: 8) {
                            Image(
                                systemName: model.available
                                    ? "checkmark.circle.fill" : "arrow.down.circle"
                            )
                            .foregroundStyle(model.available ? .green : .orange)
                            VStack(alignment: .leading, spacing: 2) {
                                Text(model.name)
                                    .font(.callout)
                                    .lineLimit(1)
                                    .truncationMode(.middle)
                                Text(model.id)
                                    .font(.caption.monospaced())
                                    .foregroundStyle(.secondary)
                                    .lineLimit(1)
                                    .truncationMode(.middle)
                            }
                            Spacer(minLength: 8)
                            Text(model.sizeBytes.map { formatByteCount($0) } ?? "–")
                                .font(.caption.monospacedDigit())
                                .foregroundStyle(.secondary)
                        }
                    }
                }
            }
        }
    }
}
