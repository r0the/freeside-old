import FreesideCore
import SwiftUI

/// Shared model catalog management for local and remote servers (`models.json`):
/// add, rename, set default, remove from catalog, and explicitly delete
/// weights of removed entries. Mutation endpoints require the management token.
struct ModelsView: View {
    @EnvironmentObject private var localServer: LocalServerViewModel
    @EnvironmentObject private var appViewModel: AppViewModel

    let kind: ProfileKind

    init(kind: ProfileKind = .local) {
        self.kind = kind
    }

    @State private var showingAdd = false
    @State private var showingToken = false
    @State private var renameTarget: CatalogModel?
    @State private var removeTarget: CatalogModel?
    @State private var deleteWeightsTarget: RemovedCatalogModel?

    private var modelCatalog: ModelCatalogViewModel {
        if kind == .local {
            return ModelCatalogViewModel(
                catalog: localServer.modelCatalog,
                errorMessage: localServer.modelCatalogError,
                message: localServer.modelCatalogMessage,
                busy: localServer.modelCatalogBusy,
                isRunning: localServer.isRunning,
                canManage: localServer.canManage,
                runningHint: "Der lokale Server muss laufen, um Modelle zu verwalten.",
                managementHint: "Der lokale Server läuft unter einem anderen Benutzer und kann hier nicht verwaltet werden.",
                loadCatalog: { clearError in await localServer.loadModelCatalog(clearError: clearError) },
                loadPresets: { await localServer.loadModelPresets() },
                clearFeedback: { localServer.clearModelCatalogFeedback() },
                addModel: { request in await localServer.addModel(request) },
                renameModel: { key, name, aliases in
                    await localServer.renameModel(key: key, name: name, aliases: aliases)
                },
                setDefaultModel: { key in await localServer.setDefaultModel(key: key) },
                removeModel: { key, newDefault in
                    await localServer.removeModel(key: key, newDefault: newDefault)
                },
                downloadModel: { key in await localServer.downloadModel(key: key) },
                cancelModelDownload: { key in await localServer.cancelModelDownload(key: key) },
                switchModel: { key in await localServer.switchModel(key: key) },
                downloadLora: { key in await localServer.downloadLora(key: key) },
                deleteModelWeights: { key in await localServer.deleteModelWeights(key: key) }
            )
        }

        return ModelCatalogViewModel(
            catalog: appViewModel.remoteModelCatalog,
            errorMessage: appViewModel.remoteModelCatalogError,
            message: appViewModel.remoteModelCatalogMessage,
            busy: appViewModel.remoteModelCatalogBusy,
            isRunning: appViewModel.remoteModelCatalogIsRunning,
            canManage: appViewModel.remoteModelCatalogCanManage,
            runningHint: "Der Remote-Server muss laufen, um Modelle zu verwalten.",
            managementHint: "Für die Remote-Modellverwaltung wird ein Management-Token benötigt.",
            loadCatalog: { clearError in await appViewModel.loadRemoteModelCatalog(clearError: clearError) },
            loadPresets: { await appViewModel.loadRemoteModelPresets() },
            clearFeedback: { appViewModel.clearRemoteModelCatalogFeedback() },
            addModel: { request in await appViewModel.addRemoteModel(request) },
            renameModel: { key, name, aliases in
                await appViewModel.renameRemoteModel(key: key, name: name, aliases: aliases)
            },
            setDefaultModel: { key in await appViewModel.setDefaultRemoteModel(key: key) },
            removeModel: { key, newDefault in
                await appViewModel.removeRemoteModel(key: key, newDefault: newDefault)
            },
            downloadModel: { key in await appViewModel.downloadRemoteModel(key: key) },
            cancelModelDownload: { key in await appViewModel.cancelRemoteModelDownload(key: key) },
            switchModel: { key in await appViewModel.switchRemoteModel(key: key) },
            downloadLora: { key in await appViewModel.downloadRemoteLora(key: key) },
            deleteModelWeights: { key in await appViewModel.deleteRemoteModelWeights(key: key) }
        )
    }

    private var catalog: ModelCatalog? { modelCatalog.catalog }

    var body: some View {
        ScrollView {
            GlassEffectContainer(spacing: 16) {
                VStack(alignment: .leading, spacing: 16) {
                    introPanel
                    if let error = modelCatalog.errorMessage {
                        Label(error, systemImage: "exclamationmark.triangle.fill")
                            .foregroundStyle(.orange)
                            .textSelection(.enabled)
                            .padding(10)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .glassEffect(.regular, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    }
                    if let message = modelCatalog.message {
                        Label(message, systemImage: "checkmark.circle")
                            .foregroundStyle(.green)
                            .padding(10)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .glassEffect(.regular, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    }
                    catalogPanel
                    if let removed = catalog?.removed, !removed.isEmpty {
                        removedPanel(removed)
                    }
                }
                .frame(maxWidth: 900, alignment: .leading)
            }
            .padding()
        }
        .navigationTitle("Modelle")
        .task {
            await modelCatalog.loadCatalog(true)
            while !Task.isCancelled {
                try? await Task.sleep(nanoseconds: 2_000_000_000)
                guard !Task.isCancelled else { break }
                await modelCatalog.loadCatalog(false)
            }
        }
        .onAppear {
            modelCatalog.clearFeedback()
        }
        .sheet(isPresented: $showingAdd) {
            AddModelSheet(modelCatalog: modelCatalog)
        }
        .sheet(isPresented: $showingToken) {
            ManagementTokenSheet()
        }
        .sheet(item: $renameTarget) { model in
            RenameModelSheet(model: model, modelCatalog: modelCatalog)
        }
        .sheet(item: $removeTarget) { model in
            RemoveModelSheet(model: model, modelCatalog: modelCatalog)
        }
        .sheet(item: $deleteWeightsTarget) { model in
            DeleteWeightsSheet(model: model, modelCatalog: modelCatalog)
        }
    }

    // MARK: - Intro

    private var introPanel: some View {
        GlassPanel(
            title: "Modellverwaltung",
            subtitle: catalog.map { "\($0.models.count) Modelle" }
        ) {
            Text(
                "Der Katalog liegt in models.json. Jedes Modell hat einen stabilen Key, der bei Umbenennungen erhalten bleibt und in Logs und Statistiken als modelKey auftaucht."
            )
            .font(.caption)
            .foregroundStyle(.secondary)
            if let defaultModel = catalog?.defaultModel {
                Text("Standardmodell-Key: \(defaultModel)")
                    .font(.caption.monospaced())
                    .foregroundStyle(.secondary)
                    .textSelection(.enabled)
            }
            if !modelCatalog.isRunning {
                Label(
                    modelCatalog.runningHint,
                    systemImage: "server.rack"
                )
                .font(.callout)
                .foregroundStyle(.orange)
            }
            if !modelCatalog.canManage {
                Label(
                    modelCatalog.managementHint,
                    systemImage: "person.crop.circle.badge.exclamationmark"
                )
                .font(.callout)
                .foregroundStyle(.orange)
            }
            Divider()
            HStack(spacing: 8) {
                Button {
                    Task { await modelCatalog.loadCatalog(true) }
                } label: {
                    Label("Aktualisieren", systemImage: "arrow.clockwise")
                }
                .buttonStyle(.glass)
                .disabled(modelCatalog.busy)

                if kind == .remote {
                    Button {
                        showingToken = true
                    } label: {
                        Label("Management-Token", systemImage: "key")
                    }
                    .buttonStyle(.glass)
                }

                Button {
                    modelCatalog.clearFeedback()
                    showingAdd = true
                } label: {
                    Label("Modell hinzufügen", systemImage: "plus")
                }
                .buttonStyle(.glassProminent)
                .disabled(
                    !modelCatalog.isRunning
                        || !modelCatalog.canManage
                        || modelCatalog.busy
                )
            }
        }
    }

    // MARK: - Active models

    private var catalogPanel: some View {
        let models = catalog?.models ?? []
        return GlassPanel(title: "Modelle", subtitle: "\(models.count) aktiv") {
            if modelCatalog.catalog == nil {
                Text(
                    modelCatalog.isRunning
                        ? "Katalog wird geladen …"
                        : "Server nicht gestartet."
                )
                .font(.callout)
                .foregroundStyle(.secondary)
            } else if models.isEmpty {
                Text("Keine Modelle im Katalog.")
                    .font(.callout)
                    .foregroundStyle(.secondary)
            } else {
                let anyPreparing = models.contains { isPreparing($0.availability?.state) }
                VStack(alignment: .leading, spacing: 10) {
                    ForEach(models) { model in
                        modelRow(model, total: models.count, anyPreparing: anyPreparing)
                        if model.key != models.last?.key {
                            Divider()
                        }
                    }
                }
            }
        }
    }

    private func isPreparing(_ state: String?) -> Bool {
        switch state {
        case "checking", "downloading", "finalizing", "cancelling": return true
        default: return false
        }
    }

    private func availabilityText(_ state: String?) -> String {
        switch state {
        case "available": return "Verfügbar"
        case "missing": return "Nicht heruntergeladen"
        case "checking": return "Prüft …"
        case "downloading": return "Lädt herunter"
        case "finalizing": return "Wird vorbereitet"
        case "cancelling": return "Wird abgebrochen"
        case "failed": return "Fehler"
        case "unknown": return "Ungeprüft"
        case .some(let other) where !other.isEmpty: return other
        default: return "Unbekannt"
        }
    }

    private func availabilityTone(_ state: String?) -> BadgeTone {
        switch state {
        case "available": return .ok
        case "checking", "downloading", "finalizing", "cancelling": return .warn
        case "missing", "failed": return .err
        default: return .neutral
        }
    }

    private func modelParameterDetails(_ model: CatalogModel) -> String {
        var parts: [String] = []
        if let defaults = model.generationDefaults {
            var values: [String] = []
            if let temperature = defaults.temperature { values.append("temperature \(temperature)") }
            if let topP = defaults.topP { values.append("topP \(topP)") }
            if let topK = defaults.topK { values.append("topK \(topK)") }
            if !values.isEmpty { parts.append("Defaults: \(values.joined(separator: ", "))") }
        }
        if let lora = model.lora { parts.append("LoRA: \(lora.id)") }
        return parts.joined(separator: " · ")
    }

    private func modelRow(_ model: CatalogModel, total: Int, anyPreparing: Bool) -> some View {
        let parameterDetails = modelParameterDetails(model)
        return VStack(alignment: .leading, spacing: 6) {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Text(model.name)
                    .font(.callout.weight(.semibold))
                    .lineLimit(1)
                if model.isDefault {
                    StatusBadge(text: "Standard", tone: .accent)
                }
                Spacer(minLength: 8)
                Text("Key \(model.key)")
                    .font(.caption.monospaced())
                    .foregroundStyle(.secondary)
                    .textSelection(.enabled)
            }
            Text(model.modelID)
                .font(.caption.monospaced())
                .foregroundStyle(.secondary)
                .lineLimit(1)
                .truncationMode(.middle)
                .textSelection(.enabled)
            if !model.aliases.isEmpty {
                Text("Aliase: \(model.aliases.joined(separator: ", "))")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            if !parameterDetails.isEmpty {
                Text(parameterDetails)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .lineLimit(2)
            }
            HStack(spacing: 6) {
                StatusBadge(
                    text: availabilityText(model.availability?.state),
                    tone: availabilityTone(model.availability?.state)
                )
                if let error = model.availability?.error, !error.isEmpty {
                    Text(error)
                        .font(.caption)
                        .foregroundStyle(.orange)
                        .lineLimit(2)
                        .textSelection(.enabled)
                }
            }
            if let download = model.availability?.download,
               model.availability?.state == "downloading"
                    || model.availability?.state == "finalizing" {
                DownloadProgressView(download: download)
            }
            HStack(spacing: 8) {
                downloadControl(model, anyPreparing: anyPreparing)
                Button {
                    modelCatalog.clearFeedback()
                    Task { await modelCatalog.switchModel(model.key) }
                } label: {
                    Label("Laden", systemImage: "arrow.up.circle")
                }
                .disabled(!modelCatalog.canManage || !modelCatalog.isRunning || modelCatalog.busy)
                if model.lora != nil {
                    Button {
                        modelCatalog.clearFeedback()
                        Task { await modelCatalog.downloadLora(model.key) }
                    } label: {
                        Label("LoRA laden", systemImage: "arrow.down.circle")
                    }
                    .disabled(!modelCatalog.canManage || !modelCatalog.isRunning || modelCatalog.busy)
                }
                if !model.isDefault {
                    Button {
                        modelCatalog.clearFeedback()
                        Task { await modelCatalog.setDefaultModel(model.key) }
                    } label: {
                        Label("Als Standard", systemImage: "star")
                    }
                    .buttonStyle(.glass)
                    .disabled(
                        !modelCatalog.canManage
                            || !modelCatalog.isRunning
                            || modelCatalog.busy
                    )
                }
                Button {
                    modelCatalog.clearFeedback()
                    renameTarget = model
                } label: {
                    Label("Umbenennen", systemImage: "pencil")
                }
                .buttonStyle(.glass)
                .disabled(
                    !modelCatalog.canManage
                        || !modelCatalog.isRunning
                        || modelCatalog.busy
                )
                Button(role: .destructive) {
                    modelCatalog.clearFeedback()
                    removeTarget = model
                } label: {
                    Label("Entfernen", systemImage: "trash")
                }
                .buttonStyle(.glass)
                .disabled(
                    !modelCatalog.canManage
                        || !modelCatalog.isRunning
                        || modelCatalog.busy
                        || total <= 1
                )
                Spacer(minLength: 0)
            }
            .controlSize(.small)
        }
    }

    @ViewBuilder
    private func downloadControl(_ model: CatalogModel, anyPreparing: Bool) -> some View {
        let state = model.availability?.state
        let unavailable = !modelCatalog.canManage
            || !modelCatalog.isRunning
            || modelCatalog.busy
        if state == "downloading" || state == "checking" {
            Button(role: .destructive) {
                modelCatalog.clearFeedback()
                Task { await modelCatalog.cancelModelDownload(model.key) }
            } label: {
                Label("Abbrechen", systemImage: "xmark.circle")
            }
            .buttonStyle(.glass)
            .disabled(unavailable)
        } else if state == "finalizing" || state == "cancelling" {
            ProgressView()
                .controlSize(.small)
        } else if state == "available" {
            Label("Heruntergeladen", systemImage: "checkmark.circle")
                .font(.caption)
                .foregroundStyle(.green)
        } else {
            Button {
                modelCatalog.clearFeedback()
                Task { await modelCatalog.downloadModel(model.key) }
            } label: {
                Label(
                    state == "failed" ? "Erneut herunterladen" : "Herunterladen",
                    systemImage: "arrow.down.circle"
                )
            }
            .buttonStyle(.glass)
            .disabled(unavailable || anyPreparing)
            .help(
                anyPreparing
                    ? "Es läuft bereits eine Vorbereitung für ein anderes Modell."
                    : "Modellgewichte herunterladen und lokal verfügbar machen."
            )
        }
    }

    // MARK: - Removed entries

    private func removedPanel(_ removed: [RemovedCatalogModel]) -> some View {
        GlassPanel(title: "Entfernte Einträge", subtitle: "\(removed.count)") {
            Text(
                "Entfernte Einträge bleiben als Tombstones erhalten, damit Keys nie wiederverwendet werden. Ihre Gewichte können hier nach ausdrücklicher Bestätigung gelöscht werden."
            )
            .font(.caption)
            .foregroundStyle(.secondary)
            VStack(alignment: .leading, spacing: 10) {
                ForEach(removed) { model in
                    removedRow(model)
                    if model.key != removed.last?.key {
                        Divider()
                    }
                }
            }
        }
    }

    private func removedRow(_ model: RemovedCatalogModel) -> some View {
        VStack(alignment: .leading, spacing: 5) {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Text(model.name)
                    .font(.callout.weight(.medium))
                    .lineLimit(1)
                StatusBadge(text: "entfernt", tone: .warn)
                Spacer(minLength: 8)
                Text("Key \(model.key)")
                    .font(.caption.monospaced())
                    .foregroundStyle(.secondary)
                    .textSelection(.enabled)
            }
            Text(model.modelID)
                .font(.caption.monospaced())
                .foregroundStyle(.secondary)
                .lineLimit(1)
                .truncationMode(.middle)
            HStack(spacing: 8) {
                if let deletedAt = model.deletedAt {
                    Text("Entfernt \(formatDateTime(deletedAt))")
                        .font(.caption2)
                        .foregroundStyle(.tertiary)
                }
                Spacer(minLength: 8)
                Button(role: .destructive) {
                    modelCatalog.clearFeedback()
                    deleteWeightsTarget = model
                } label: {
                    Label("Gewichte löschen …", systemImage: "trash.slash")
                }
                .buttonStyle(.glass)
                .disabled(
                    !modelCatalog.canManage
                        || !modelCatalog.isRunning
                        || modelCatalog.busy
                )
            }
        }
    }
}

// MARK: - Management token sheet

private struct ManagementTokenSheet: View {
    @Environment(\.dismiss) private var dismiss
    @EnvironmentObject private var appViewModel: AppViewModel

    @State private var token = ""
    @State private var localError: String?

    private var canSave: Bool {
        !token.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Management-Token")
                .font(.headline)
            Text(
                "Der Token liegt auf dem Remote-Server neben der state.json in der Datei management-token (oder in FREESIDE_MANAGEMENT_TOKEN). Er wird nur in der Keychain gespeichert."
            )
            .font(.caption)
            .foregroundStyle(.secondary)
            SecureField("Management-Token", text: $token)
                .textFieldStyle(.roundedBorder)
                .autocorrectionDisabled()
            if let localError {
                Label(localError, systemImage: "exclamationmark.triangle")
                    .font(.caption)
                    .foregroundStyle(.orange)
                    .textSelection(.enabled)
            }
            Divider()
            HStack {
                Button("Abbrechen") { dismiss() }
                    .buttonStyle(.glass)
                    .keyboardShortcut(.cancelAction)
                Spacer()
                Button("Speichern") { save() }
                    .buttonStyle(.glassProminent)
                    .keyboardShortcut(.defaultAction)
                    .disabled(!canSave)
            }
        }
        .padding()
        .frame(width: 460)
    }

    private func save() {
        localError = nil
        if let error = appViewModel.saveRemoteManagementToken(token) {
            localError = error
            return
        }
        dismiss()
        Task { await appViewModel.loadRemoteModelCatalog() }
    }
}

// MARK: - Add sheet

private struct AddModelSheet: View {
    @Environment(\.dismiss) private var dismiss
    let modelCatalog: ModelCatalogViewModel

    @State private var id = ""
    @State private var name = ""
    @State private var aliasesText = ""
    @State private var temperatureText = ""
    @State private var topPText = ""
    @State private var topKText = ""
    @State private var loraIDText = ""
    @State private var loraRevisionText = ""
    @State private var loraPathText = ""
    @State private var makeDefault = false
    @State private var presets: [ModelPreset] = []
    @State private var selectedPreset = ""
    @State private var localError: String?
    @State private var submitting = false

    private var canSubmit: Bool {
        (!id.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || !selectedPreset.isEmpty)
            && !submitting
            && !modelCatalog.busy
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Modell hinzufügen")
                .font(.headline)
            Text(
                "Das Modell wird in models.json aufgenommen und erhält automatisch einen stabilen Key. Die Gewichte werden nicht sofort geladen; die Verfügbarkeit wird im Hintergrund geprüft."
            )
            .font(.caption)
            .foregroundStyle(.secondary)
            if !presets.isEmpty {
                Picker("Kuratiertes Modell", selection: $selectedPreset) {
                    Text("Eigene Modell-ID").tag("")
                    ForEach(presets) { preset in
                        Text(preset.name).tag(preset.id)
                    }
                }
                .pickerStyle(.menu)
            }
            sheetField("Modell-ID (Hugging Face)", text: $id, prompt: "unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_XL")
            sheetField("Anzeigename (optional)", text: $name, prompt: "Qwen4-35B-A3B")
            sheetField("Aliase (kommagetrennt)", text: $aliasesText, prompt: "qwen, q4")
            sheetField("Temperature (optional)", text: $temperatureText, prompt: "0.7")
            sheetField("Top P (optional)", text: $topPText, prompt: "0.9")
            sheetField("Top K (optional)", text: $topKText, prompt: "40")
            sheetField("LoRA-ID (optional)", text: $loraIDText, prompt: "owner/adapter")
            sheetField("LoRA-Revision (optional)", text: $loraRevisionText, prompt: "main")
            sheetField("LoRA-lokaler Pfad (optional)", text: $loraPathText, prompt: "~/loras/german")
            Toggle("Als Standardmodell verwenden", isOn: $makeDefault)
                .toggleStyle(.switch)
            if let localError {
                Label(localError, systemImage: "exclamationmark.triangle")
                    .font(.caption)
                    .foregroundStyle(.orange)
                    .textSelection(.enabled)
            }
            Divider()
            HStack {
                Button("Abbrechen") { dismiss() }
                    .buttonStyle(.glass)
                    .keyboardShortcut(.cancelAction)
                Spacer()
                Button("Hinzufügen") {
                    Task { await submit() }
                }
                .buttonStyle(.glassProminent)
                .keyboardShortcut(.defaultAction)
                .disabled(!canSubmit)
            }
        }
        .padding()
        .frame(width: 520)
        .task {
            presets = await modelCatalog.loadPresets()
        }
    }

    private func submit() async {
        localError = nil
        let preset = presets.first { $0.id == selectedPreset }
        let trimmedID = preset?.id ?? id.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmedID.isEmpty else {
            localError = "Modell-ID darf nicht leer sein."
            return
        }
        let trimmedName = preset?.name ?? name.trimmingCharacters(in: .whitespacesAndNewlines)
        let aliases = preset?.aliases ?? aliasesText
            .split(separator: ",")
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
            .filter { !$0.isEmpty }
        func optionalDouble(_ text: String, named name: String, range: ClosedRange<Double>) -> Double?? {
            let value = text.trimmingCharacters(in: .whitespacesAndNewlines)
            if value.isEmpty { return .some(nil) }
            guard let number = Double(value), range.contains(number) else {
                return nil
            }
            return .some(number)
        }
        guard let temperature = optionalDouble(temperatureText, named: "Temperature", range: 0...2),
              let topP = optionalDouble(topPText, named: "Top P", range: 0...1)
        else {
            localError = "Temperature oder Top P ist ungültig."
            return
        }
        let topKTextTrimmed = topKText.trimmingCharacters(in: .whitespacesAndNewlines)
        let topK: Int?
        if topKTextTrimmed.isEmpty {
            topK = nil
        } else if let value = Int(topKTextTrimmed), value >= 0 {
            topK = value
        } else {
            localError = "Top K muss eine nichtnegative Ganzzahl sein."
            return
        }
        let generationDefaults = GenerationDefaults(
            temperature: temperature,
            topP: topP,
            topK: topK
        )
        let loraID = loraIDText.trimmingCharacters(in: .whitespacesAndNewlines)
        let lora = loraID.isEmpty ? nil : LoraReference(
            id: loraID,
            revision: loraRevisionText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                ? nil : loraRevisionText.trimmingCharacters(in: .whitespacesAndNewlines),
            path: loraPathText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                ? nil : loraPathText.trimmingCharacters(in: .whitespacesAndNewlines)
        )
        submitting = true
        defer { submitting = false }
        let request = ModelAddRequest(
            id: trimmedID,
            name: trimmedName.isEmpty ? nil : trimmedName,
            aliases: aliases,
            generationDefaults: generationDefaults,
            lora: lora,
            makeDefault: makeDefault
        )
        if await modelCatalog.addModel(request) {
            dismiss()
        } else {
            localError = modelCatalog.errorMessage ?? "Modell konnte nicht hinzugefügt werden."
        }
    }
}

// MARK: - Rename sheet

private struct RenameModelSheet: View {
    @Environment(\.dismiss) private var dismiss

    let model: CatalogModel
    let modelCatalog: ModelCatalogViewModel
    @State private var name: String
    @State private var aliasesText: String
    @State private var localError: String?
    @State private var submitting = false

    init(model: CatalogModel, modelCatalog: ModelCatalogViewModel) {
        self.model = model
        self.modelCatalog = modelCatalog
        _name = State(initialValue: model.name)
        _aliasesText = State(initialValue: model.aliases.joined(separator: ", "))
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Modell umbenennen")
                .font(.headline)
            Text("Key \(model.key) bleibt unverändert; Logs und Statistiken behalten ihre Zuordnung.")
                .font(.caption.monospaced())
                .foregroundStyle(.secondary)
                .textSelection(.enabled)
            sheetField("Anzeigename", text: $name, prompt: "Anzeigename")
            sheetField("Aliase (kommagetrennt)", text: $aliasesText, prompt: "alias1, alias2")
            Text("Aliase leer lassen, um alle zu entfernen.")
                .font(.caption2)
                .foregroundStyle(.secondary)
            if let localError {
                Label(localError, systemImage: "exclamationmark.triangle")
                    .font(.caption)
                    .foregroundStyle(.orange)
                    .textSelection(.enabled)
            }
            Divider()
            HStack {
                Button("Abbrechen") { dismiss() }
                    .buttonStyle(.glass)
                    .keyboardShortcut(.cancelAction)
                Spacer()
                Button("Speichern") {
                    Task { await submit() }
                }
                .buttonStyle(.glassProminent)
                .keyboardShortcut(.defaultAction)
                .disabled(
                    name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                        || submitting
                        || modelCatalog.busy
                )
            }
        }
        .padding()
        .frame(width: 460)
    }

    private func submit() async {
        localError = nil
        let trimmedName = name.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmedName.isEmpty else {
            localError = "Anzeigename darf nicht leer sein."
            return
        }
        let aliases = aliasesText
            .split(separator: ",")
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
            .filter { !$0.isEmpty }
        submitting = true
        defer { submitting = false }
        if await modelCatalog.renameModel(model.key, trimmedName, aliases) {
            dismiss()
        } else {
            localError = modelCatalog.errorMessage ?? "Modell konnte nicht umbenannt werden."
        }
    }
}

// MARK: - Remove sheet

private struct RemoveModelSheet: View {
    @Environment(\.dismiss) private var dismiss

    let model: CatalogModel
    let modelCatalog: ModelCatalogViewModel
    @State private var newDefaultKey = ""
    @State private var localError: String?
    @State private var submitting = false

    private var candidates: [CatalogModel] {
        (modelCatalog.catalog?.models ?? []).filter { $0.key != model.key }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Modell entfernen?")
                .font(.headline)
            Text("\(model.name) (\(model.modelID)) wird aus dem Katalog entfernt. Der Eintrag bleibt als Tombstone erhalten; die Gewichte werden nicht gelöscht.")
                .font(.callout)
                .fixedSize(horizontal: false, vertical: true)
            Text("Key \(model.key)")
                .font(.caption.monospaced())
                .foregroundStyle(.secondary)
                .textSelection(.enabled)
            if model.isDefault {
                if candidates.isEmpty {
                    Label(
                        "Das letzte Modell kann nicht entfernt werden. Füge zuerst ein weiteres Modell hinzu.",
                        systemImage: "exclamationmark.triangle"
                    )
                    .font(.caption)
                    .foregroundStyle(.orange)
                } else {
                    VStack(alignment: .leading, spacing: 4) {
                        Text("Neues Standardmodell")
                            .font(.caption.weight(.semibold))
                            .foregroundStyle(.secondary)
                        Picker("Neues Standardmodell", selection: $newDefaultKey) {
                            ForEach(candidates) { candidate in
                                Text(candidate.name).tag(candidate.key)
                            }
                        }
                        .labelsHidden()
                        .onAppear {
                            if newDefaultKey.isEmpty {
                                newDefaultKey = candidates.first?.key ?? ""
                            }
                        }
                    }
                }
            } else {
                Text("Die Gewichte bleiben erhalten und können anschließend unter „Entfernte Einträge“ nach Bestätigung gelöscht werden.")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            if let localError {
                Label(localError, systemImage: "exclamationmark.triangle")
                    .font(.caption)
                    .foregroundStyle(.orange)
                    .textSelection(.enabled)
            }
            Divider()
            HStack {
                Button("Abbrechen") { dismiss() }
                    .buttonStyle(.glass)
                    .keyboardShortcut(.cancelAction)
                Spacer()
                Button(role: .destructive) {
                    Task { await submit() }
                } label: {
                    Text("Aus Katalog entfernen")
                }
                .buttonStyle(.glass)
                .keyboardShortcut(.defaultAction)
                .disabled(
                    submitting
                        || modelCatalog.busy
                        || (model.isDefault && newDefaultKey.isEmpty)
                )
            }
        }
        .padding()
        .frame(width: 460)
    }

    private func submit() async {
        localError = nil
        submitting = true
        defer { submitting = false }
        let newDefault = model.isDefault ? newDefaultKey : nil
        if await modelCatalog.removeModel(model.key, newDefault) {
            dismiss()
        } else {
            localError = modelCatalog.errorMessage ?? "Modell konnte nicht entfernt werden."
        }
    }
}

// MARK: - Delete weights sheet

private struct DeleteWeightsSheet: View {
    @Environment(\.dismiss) private var dismiss

    let model: RemovedCatalogModel
    let modelCatalog: ModelCatalogViewModel
    @State private var confirmation = ""
    @State private var localError: String?
    @State private var submitting = false

    private var matchesKey: Bool {
        confirmation.trimmingCharacters(in: .whitespacesAndNewlines) == model.key
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Label("Gewichte endgültig löschen?", systemImage: "exclamationmark.triangle.fill")
                .font(.headline)
                .foregroundStyle(.red)
            Text(
                "Die Gewichte von \(model.name) (\(model.modelID)) werden aus dem Splash-Model-Store und dem HuggingFace-Cache entfernt, soweit sie nicht mehr von anderen Modellen geteilt werden. Das ist nicht rückgängig zu machen."
            )
            .font(.callout)
            .fixedSize(horizontal: false, vertical: true)
            Text("Key: \(model.key)")
                .font(.caption.monospaced())
                .foregroundStyle(.secondary)
                .textSelection(.enabled)
            VStack(alignment: .leading, spacing: 4) {
                Text("Zur Bestätigung den Key eingeben")
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(.secondary)
                TextField(model.key, text: $confirmation)
                    .textFieldStyle(.roundedBorder)
                    .font(.body.monospaced())
                    .autocorrectionDisabled()
            }
            Text("Wenn ein anderes aktives Modell dieselbe Modell-ID nutzt, lehnt der Server das Löschen ab.")
                .font(.caption2)
                .foregroundStyle(.secondary)
            if let localError {
                Label(localError, systemImage: "exclamationmark.triangle")
                    .font(.caption)
                    .foregroundStyle(.orange)
                    .textSelection(.enabled)
            }
            Divider()
            HStack {
                Button("Abbrechen") { dismiss() }
                    .buttonStyle(.glass)
                    .keyboardShortcut(.cancelAction)
                Spacer()
                Button(role: .destructive) {
                    Task { await submit() }
                } label: {
                    Text("Gewichte löschen")
                }
                .buttonStyle(.glass)
                .keyboardShortcut(.defaultAction)
                .disabled(!matchesKey || submitting || modelCatalog.busy)
            }
        }
        .padding()
        .frame(width: 500)
    }

    private func submit() async {
        localError = nil
        submitting = true
        defer { submitting = false }
        if await modelCatalog.deleteModelWeights(model.key) {
            dismiss()
        } else {
            localError = modelCatalog.errorMessage ?? "Gewichte konnten nicht gelöscht werden."
        }
    }
}

// MARK: - Helpers

private func sheetField(_ label: String, text: Binding<String>, prompt: String) -> some View {
    VStack(alignment: .leading, spacing: 4) {
        Text(label)
            .font(.caption.weight(.semibold))
            .foregroundStyle(.secondary)
        TextField(prompt, text: text)
            .textFieldStyle(.roundedBorder)
            .autocorrectionDisabled()
    }
}

private func sheetEditor(_ label: String, text: Binding<String>, placeholder: String) -> some View {
    VStack(alignment: .leading, spacing: 4) {
        Text(label)
            .font(.caption.weight(.semibold))
            .foregroundStyle(.secondary)
        TextEditor(text: text)
            .font(.caption.monospaced())
            .frame(height: 56)
            .overlay(alignment: .topLeading) {
                if text.wrappedValue.isEmpty {
                    Text(placeholder)
                        .font(.caption.monospaced())
                        .foregroundStyle(.tertiary)
                        .padding(.top, 4)
                        .padding(.leading, 5)
                        .allowsHitTesting(false)
                }
            }
            .overlay(
                RoundedRectangle(cornerRadius: 6)
                    .strokeBorder(.secondary.opacity(0.3))
            )
    }
}
