import AppKit
import FreesideCore
import SwiftUI

private struct QRSheetItem: Identifiable {
    let id = UUID()
    let name: String
}

/// Tunnel peers: create a peer, show its profile QR code, rotate or remove it.
///
/// The server generates all keys and the profile; the client only scans the
/// QR code with the official WireGuard app. Enrolment endpoints are only
/// available on the local listener.
struct WireguardTabView: View {
    @EnvironmentObject private var viewModel: AppViewModel
    @EnvironmentObject private var localServer: LocalServerViewModel
    let profile: ServerProfile?

    @State private var name = ""
    @State private var note = ""
    @State private var presharedKey = true
    @State private var notice: String?
    @State private var localError: String?
    @State private var qrItem: QRSheetItem?
    @State private var qrImageData: Data?
    @State private var qrLoading = false
    @State private var rotateTarget: WireguardPeer?
    @State private var deleteTarget: WireguardPeer?

    private var errorText: String? {
        localError ?? viewModel.wireguardError
    }

    var body: some View {
        ScrollView {
            GlassEffectContainer(spacing: 16) {
                VStack(alignment: .leading, spacing: 16) {
                    addPanel
                    peersPanel
                }
                .frame(maxWidth: 900, alignment: .leading)
            }
            .padding()
        }
        .task(id: profile?.baseURL) {
            notice = nil
            localError = nil
            await viewModel.loadWireguardPeers(for: profile)
        }
        .sheet(item: $qrItem) { item in
            qrSheet(item)
        }
        .alert(
            "Schlüssel rotieren?",
            isPresented: Binding(
                get: { rotateTarget != nil },
                set: { if !$0 { rotateTarget = nil } }
            ),
            presenting: rotateTarget
        ) { peer in
            Button("Rotieren") {
                Task { await rotate(peer) }
            }
            Button("Abbrechen", role: .cancel) { rotateTarget = nil }
        } message: { peer in
            Text("Für \(peer.name) werden neue Schlüssel erzeugt. Das bisherige Profil wird ungültig.")
        }
        .alert(
            "Peer löschen?",
            isPresented: Binding(
                get: { deleteTarget != nil },
                set: { if !$0 { deleteTarget = nil } }
            ),
            presenting: deleteTarget
        ) { peer in
            Button("Löschen", role: .destructive) {
                Task { await delete(peer) }
            }
            Button("Abbrechen", role: .cancel) { deleteTarget = nil }
        } message: { peer in
            Text("\(peer.name) (\(peer.allowedIps.joined(separator: ", "))) wird vom Server entfernt.")
        }
    }

    // MARK: - Create peer

    private var addPanel: some View {
        GlassPanel(title: "Peer anlegen") {
            Text(
                "Der Server erzeugt Schlüssel und Adresse. Das Gerät importiert das Profil anschließend per QR-Code in die offizielle WireGuard-App."
            )
            .font(.caption)
            .foregroundStyle(.secondary)
            Text("Endpoint im Peer-Profil: \(peerEndpoint)")
                .font(.caption.monospaced())
                .foregroundStyle(.secondary)
                .textSelection(.enabled)
            field("Name", text: $name, prompt: "iphone")
            field("Notiz (optional)", text: $note, prompt: "Beispielgerät")
            Toggle("Preshared Key verwenden", isOn: $presharedKey)
                .toggleStyle(.switch)
            if let errorText {
                Label(errorText, systemImage: "exclamationmark.triangle")
                    .foregroundStyle(.orange)
                    .textSelection(.enabled)
            }
            if let notice {
                Label(notice, systemImage: "checkmark.circle")
                    .foregroundStyle(.green)
            }
            Divider()
            HStack(spacing: 8) {
                Button {
                    Task { await addPeer() }
                } label: {
                    Text("Peer anlegen")
                }
                .buttonStyle(.glassProminent)
                .disabled(
                    profile == nil
                        || viewModel.wireguardBusy
                        || name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                )
                Button {
                    notice = nil
                    localError = nil
                    Task { await viewModel.loadWireguardPeers(for: profile) }
                } label: {
                    Text("Aktualisieren")
                }
                .buttonStyle(.glass)
                .disabled(viewModel.wireguardBusy)
            }
        }
    }

    // MARK: - Peers

    private var peersPanel: some View {
        let peers = viewModel.wireguardPeers
        return GlassPanel(title: "Peers") {
            if peers.isEmpty {
                Text("Noch keine Peers angelegt.")
                    .font(.callout)
                    .foregroundStyle(.secondary)
            } else {
                VStack(alignment: .leading, spacing: 10) {
                    ForEach(peers) { peer in
                        peerRow(peer)
                        if peer.id != peers.last?.id {
                            Divider()
                        }
                    }
                }
            }
            if let errorText {
                Label(errorText, systemImage: "exclamationmark.triangle")
                    .foregroundStyle(.orange)
                    .textSelection(.enabled)
            }
            if let notice {
                Label(notice, systemImage: "checkmark.circle")
                    .foregroundStyle(.green)
            }
        }
    }

    private func peerRow(_ peer: WireguardPeer) -> some View {
        HStack(alignment: .top, spacing: 12) {
            VStack(alignment: .leading, spacing: 3) {
                HStack(spacing: 6) {
                    Text(peer.name)
                        .font(.callout.weight(.medium))
                    if peer.presharedKeySet == true {
                        StatusBadge(text: "PSK", tone: .ok)
                    }
                    if peer.hasStoredPrivateKey == false {
                        StatusBadge(text: "externer Schlüssel", tone: .warn)
                    }
                }
                Text(peer.allowedIps.joined(separator: ", "))
                    .font(.caption.monospaced())
                    .foregroundStyle(.secondary)
                if let note = peer.note, !note.isEmpty {
                    Text(note)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
                if let created = peer.createdAt, !created.isEmpty {
                    Text("Angelegt \(formatDateTime(created))")
                        .font(.caption2)
                        .foregroundStyle(.tertiary)
                }
            }
            Spacer(minLength: 8)
            HStack(spacing: 6) {
                Button {
                    openQR(for: peer.name)
                } label: {
                    Label("QR-Code", systemImage: "qrcode")
                }
                .buttonStyle(.glass)
                .disabled(viewModel.wireguardBusy)

                Button {
                    copyProfile(for: peer.name)
                } label: {
                    Label("Konfiguration kopieren", systemImage: "doc.on.doc")
                }
                .buttonStyle(.glass)
                .disabled(viewModel.wireguardBusy)

                Button {
                    rotateTarget = peer
                } label: {
                    Label("Rotieren", systemImage: "arrow.triangle.2.circlepath")
                }
                .buttonStyle(.glass)
                .disabled(viewModel.wireguardBusy)

                Button(role: .destructive) {
                    deleteTarget = peer
                } label: {
                    Label("Löschen", systemImage: "trash")
                }
                .buttonStyle(.glass)
                .disabled(viewModel.wireguardBusy)
            }
        }
    }

    // MARK: - QR sheet

    private func qrSheet(_ item: QRSheetItem) -> some View {
        VStack(spacing: 12) {
            Text("QR-Code für \(item.name)")
                .font(.headline)
            if qrLoading {
                ProgressView()
                    .frame(width: 300, height: 300)
            } else if let data = qrImageData, let image = NSImage(data: data) {
                Image(nsImage: image)
                    .interpolation(.none)
                    .resizable()
                    .scaledToFit()
                    .frame(width: 300, height: 300)
                    .padding(8)
                    .background(Color.white, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
            } else {
                VStack(spacing: 8) {
                    Image(systemName: "qrcode")
                        .font(.system(size: 42))
                        .foregroundStyle(.secondary)
                    Text("QR-Code konnte nicht geladen werden.")
                        .font(.callout)
                    if let errorText {
                        Text(errorText)
                            .font(.caption)
                            .foregroundStyle(.orange)
                            .multilineTextAlignment(.center)
                            .textSelection(.enabled)
                    }
                }
                .frame(width: 300, height: 300)
            }
            Text(
                "Mit der offiziellen WireGuard-App scannen. Das Profil enthält den privaten Schlüssel dieses Peers – nur auf dem vorgesehenen Gerät importieren."
            )
            .font(.caption)
            .foregroundStyle(.secondary)
            .multilineTextAlignment(.center)
            .frame(maxWidth: 340)
            HStack(spacing: 8) {
                Button {
                    copyProfile(for: item.name)
                } label: {
                    Label("JSON kopieren", systemImage: "doc.on.doc")
                }
                .buttonStyle(.glass)
                Button("Schließen") {
                    qrItem = nil
                }
                .buttonStyle(.glass)
                .keyboardShortcut(.cancelAction)
            }
        }
        .padding(20)
        .frame(width: 420)
    }

    // MARK: - Actions

    private var peerEndpoint: String {
        localServer.publicEndpoint
            ?? localServer.wireguardConfig?.effectiveEndpoint
            ?? "–"
    }

    private func addPeer() async {
        localError = nil
        notice = nil
        await localServer.refreshPublicEndpoint()
        let trimmedName = name.trimmingCharacters(in: .whitespacesAndNewlines)
        let trimmedNote = note.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let peer = await viewModel.createWireguardPeer(
            for: profile,
            name: trimmedName,
            note: trimmedNote.isEmpty ? nil : trimmedNote,
            presharedKey: presharedKey
        ) else {
            localError = viewModel.wireguardError
            return
        }
        name = ""
        note = ""
        notice = "Peer \(peer.name) angelegt (\(peer.allowedIps.joined(separator: ", ")))."
        openQR(for: peer.name)
    }

    private func copyProfile(for peerName: String) {
        localError = nil
        notice = nil
        Task {
            guard let json = await viewModel.loadWireguardPeerProfileJSON(
                for: profile, name: peerName
            ) else {
                localError = viewModel.wireguardError
                return
            }
            let pasteboard = NSPasteboard.general
            pasteboard.clearContents()
            pasteboard.setString(json, forType: .string)
            notice = "WireGuard-JSON für \(peerName) kopiert (enthält Schlüssel)."
        }
    }

    private func openQR(for peerName: String) {
        localError = nil
        qrImageData = nil
        qrLoading = true
        qrItem = QRSheetItem(name: peerName)
        Task {
            let data = await viewModel.loadWireguardQR(for: profile, name: peerName)
            guard qrItem?.name == peerName else { return }
            qrImageData = data
            qrLoading = false
            if data == nil {
                localError = viewModel.wireguardError
            }
        }
    }

    private func rotate(_ peer: WireguardPeer) async {
        rotateTarget = nil
        localError = nil
        notice = nil
        if await viewModel.rotateWireguardPeer(for: profile, name: peer.name) {
            notice = "Schlüssel für \(peer.name) rotiert. Bitte neuen QR-Code scannen."
            openQR(for: peer.name)
        } else {
            localError = viewModel.wireguardError
        }
    }

    private func delete(_ peer: WireguardPeer) async {
        deleteTarget = nil
        localError = nil
        notice = nil
        await viewModel.deleteWireguardPeer(for: profile, name: peer.name)
        if viewModel.wireguardError == nil {
            notice = "Peer \(peer.name) gelöscht."
        } else {
            localError = viewModel.wireguardError
        }
    }

    private func field(
        _ label: String,
        text: Binding<String>,
        prompt: String
    ) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(label)
                .font(.caption.weight(.semibold))
                .foregroundStyle(.secondary)
            TextField(prompt, text: text)
                .textFieldStyle(.roundedBorder)
                .autocorrectionDisabled()
        }
    }
}
